use log::debug;

use crate::define_instruction;
use crate::executor::ext::VmExecutionError;
use crate::executor::interpreted::implimentation::{
    RegisterFileExt, VmHeapExt, VmInterpretedExecutor, VmMemorySectionExt,
};
use crate::executor::interpreted::opcode_decoder::RegisterType;

define_instruction!(
    Allocate,
    "Allocates a heap section of size from `reg_size` and stores the section index in `reg_target`.",
    [
        (reg_target: RegisterType, "Register to store the section index"),
        (reg_size: RegisterType, "Register containing the allocation size in bytes")
    ],
    [Allocation],
    allocate_handler
);

define_instruction!(
    Deallocate,
    "Frees the heap section at the index given in `reg_target`.",
    [
        (reg_target: RegisterType, "Register containing the section index to free")
    ],
    [Allocation],
    deallocate_handler
);

/// Object header layout, matching the compiler's OBJECT_HEADER_SIZE: the descriptor id in the
/// first slot, the reference count in the second, then fields.
pub const DESCRIPTOR_OFFSET: usize = 0;
pub const REFCOUNT_OFFSET: usize = 8;

/// Reserved descriptor id stamped into the header of every string. Strings carry no reference
/// fields, so it is never registered in the descriptor table: `release_cascade` looks it up, finds
/// nothing, and frees the section with no children to release. Using a value structs can never
/// reach (descriptor ids are dense from zero) keeps it from colliding with a real type.
pub const STRING_DESCRIPTOR_ID: u64 = u64::MAX;

/// String content layout, following the shared object header: byte length, then the bytes.
pub const STRING_LENGTH_OFFSET: usize = 16;
pub const STRING_BYTES_OFFSET: usize = 24;

/// Array layout, the same shape as a string: element count after the header, then the elements
/// (one u64 register value each).
pub const ARRAY_LENGTH_OFFSET: usize = 16;
pub const ARRAY_DATA_OFFSET: usize = 24;

/// The growable-object header, following the shared object header: logical length, capacity, then
/// the backing array's section index. The list defined this shape and the string buffer reuses it,
/// so the names are `GROWABLE_*` rather than list-specific (`plans/GROWABLE_BUFFER.md`). The
/// backing array stores the elements; its own length field holds the logical count (so element
/// tracing on free visits only valid slots), while the capacity records the allocated room. The
/// backing is a traced reference field of the growable object.
pub const GROWABLE_LEN_OFFSET: usize = 16;
pub const GROWABLE_CAP_OFFSET: usize = 24;
pub const GROWABLE_BACKING_OFFSET: usize = 32;
pub const GROWABLE_HEADER_SIZE: usize = 40;

/// A hash map `[descriptor][refcount][size][cap][value_ref][entries]`. `size` is the number of
/// occupied entries and `cap` the slot count (a power of two). `value_ref` is 1 when values are
/// reference-counted (so one descriptor serves maps of any value type). `entries` is the section
/// index of a raw open-addressing table of `cap` slots, each two u64s (key section index, value),
/// with `MAP_EMPTY_KEY` marking a free slot.
pub const MAP_SIZE_OFFSET: usize = 16;
pub const MAP_CAP_OFFSET: usize = 24;
pub const MAP_VALUE_REF_OFFSET: usize = 32;
pub const MAP_ENTRIES_OFFSET: usize = 40;
pub const MAP_OBJ_SIZE: usize = 48;
/// Sentinel key marking an empty slot. No heap section index is `u64::MAX`.
pub const MAP_EMPTY_KEY: u64 = u64::MAX;

/// Allocate a reference-counted string section holding `bytes`, with the shared object header
/// (`[descriptor id][refcount][byte length][bytes]`) and a refcount of 1. Returns the section index.
/// Used by the string-producing builtins (the read builtins and the buffer's finish-into-string).
/// String literals build their object in the compiler lowering instead, so the neutral ISA holds no
/// string layout (see `plans/INSTRUCTION_SET_DOCTRINE.md`).
pub fn alloc_rc_string(
    executor: &mut VmInterpretedExecutor,
    bytes: &[u8],
) -> Result<usize, VmExecutionError> {
    let section_idx = executor.heap_mut().alloc(STRING_BYTES_OFFSET + bytes.len())?;
    let section = executor.heap_mut().section_mut(section_idx)?;

    section
        .bytes_n_with_offset_mut(size_of::<u64>(), DESCRIPTOR_OFFSET)?
        .copy_from_slice(&STRING_DESCRIPTOR_ID.to_be_bytes());
    section
        .bytes_n_with_offset_mut(size_of::<u64>(), REFCOUNT_OFFSET)?
        .copy_from_slice(&1u64.to_be_bytes());
    section
        .bytes_n_with_offset_mut(size_of::<u64>(), STRING_LENGTH_OFFSET)?
        .copy_from_slice(&(bytes.len() as u64).to_be_bytes());
    section
        .bytes_n_with_offset_mut(bytes.len(), STRING_BYTES_OFFSET)?
        .copy_from_slice(bytes);

    Ok(section_idx)
}

/// Read a u64 from a heap section at a byte offset.
fn read_u64_at(
    executor: &VmInterpretedExecutor,
    section_idx: usize,
    offset: usize,
) -> Result<u64, VmExecutionError> {
    let section = executor.heap().section(section_idx)?;
    let slice = section.bytes_n_with_offset(size_of::<u64>(), offset)?;
    let arr: [u8; 8] = slice
        .try_into()
        .map_err(|_| VmExecutionError::NullPointerException)?;
    Ok(u64::from_be_bytes(arr))
}

/// Write a u64 into a heap section at a byte offset.
fn write_u64_at(
    executor: &mut VmInterpretedExecutor,
    section_idx: usize,
    offset: usize,
    value: u64,
) -> Result<(), VmExecutionError> {
    executor
        .heap_mut()
        .section_mut(section_idx)?
        .bytes_n_with_offset_mut(size_of::<u64>(), offset)?
        .copy_from_slice(&value.to_be_bytes());
    Ok(())
}

/// Ensure the growable object at `obj` (the shared `[len][cap][backing]` layout the list defined)
/// has room for `additional` more elements of `stride` bytes each, growing the backing when
/// needed. Returns the possibly new backing section index.
///
/// This is the one grow routine every growable collection shares, parameterized by element stride:
/// the list is this at stride 8, the byte buffer at stride 1, and a future fixed-size-struct
/// collection at stride N (see `plans/GROWABLE_BUFFER.md`). Growth doubles the capacity (starting
/// at 4) until the need fits, so a bulk append larger than one doubling still lands in a single
/// reallocation. The occupied region moves as one bulk byte copy: storage moves wholesale and
/// ownership of the elements moves with it, so there is no per-element retain or release at any
/// stride, and the old backing is freed without releasing elements for the same reason. The
/// backing's own length field (the traced element count) is carried over unchanged; length
/// bookkeeping belongs to the caller, this routine only moves storage.
///
/// Precondition: the object owns its backing solely (refcount 1). Freeing on grow is only sound
/// under that. The buffer satisfies it by construction (its backing is allocated inside `buf_new`
/// and never escapes). `list(arr)` does not: it shares the source array as the backing, so a grow
/// frees a still-live array. The `list(arr)` lowering satisfies the precondition by cloning the
/// source array into a fresh, uniquely-owned backing rather than sharing it.
pub fn growable_reserve(
    executor: &mut VmInterpretedExecutor,
    obj: usize,
    additional: usize,
    stride: usize,
) -> Result<usize, VmExecutionError> {
    let len = read_u64_at(executor, obj, GROWABLE_LEN_OFFSET)? as usize;
    let cap = read_u64_at(executor, obj, GROWABLE_CAP_OFFSET)? as usize;
    let backing = read_u64_at(executor, obj, GROWABLE_BACKING_OFFSET)? as usize;

    let needed = len
        .checked_add(additional)
        .ok_or(VmExecutionError::InvalidMemoryAccess)?;
    if needed <= cap {
        return Ok(backing);
    }

    let mut new_cap = if cap == 0 {
        4
    } else {
        cap.checked_mul(2)
            .ok_or(VmExecutionError::InvalidMemoryAccess)?
    };
    while new_cap < needed {
        new_cap = new_cap
            .checked_mul(2)
            .ok_or(VmExecutionError::InvalidMemoryAccess)?;
    }
    let data_bytes = new_cap
        .checked_mul(stride)
        .and_then(|b| b.checked_add(ARRAY_DATA_OFFSET))
        .ok_or(VmExecutionError::InvalidMemoryAccess)?;

    let backing_desc = read_u64_at(executor, backing, DESCRIPTOR_OFFSET)?;
    let backing_len = read_u64_at(executor, backing, ARRAY_LENGTH_OFFSET)?;
    // The occupied bytes, lifted out before the new section is borrowed mutably.
    let occupied = executor
        .heap()
        .section(backing)?
        .bytes_n_with_offset(len * stride, ARRAY_DATA_OFFSET)?
        .to_vec();

    let new = executor.heap_mut().alloc(data_bytes)?;
    write_u64_at(executor, new, DESCRIPTOR_OFFSET, backing_desc)?;
    write_u64_at(executor, new, REFCOUNT_OFFSET, 1)?;
    write_u64_at(executor, new, ARRAY_LENGTH_OFFSET, backing_len)?;
    if !occupied.is_empty() {
        executor
            .heap_mut()
            .section_mut(new)?
            .bytes_n_with_offset_mut(occupied.len(), ARRAY_DATA_OFFSET)?
            .copy_from_slice(&occupied);
    }
    // The elements moved to the new backing, so free the old section without releasing them.
    executor.heap_mut().free(backing)?;

    write_u64_at(executor, obj, GROWABLE_BACKING_OFFSET, new as u64)?;
    write_u64_at(executor, obj, GROWABLE_CAP_OFFSET, new_cap as u64)?;
    Ok(new)
}

define_instruction!(
    IncRef,
    "Increments the reference count in the header of the object whose section index is in `reg_target`.",
    [(reg_target: RegisterType, "Register containing the object's section index")],
    [Allocation],
    incref_handler
);

define_instruction!(
    DecRef,
    "Decrements the reference count of the object in `reg_target`, freeing the section when the count reaches zero.",
    [(reg_target: RegisterType, "Register containing the object's section index")],
    [Allocation],
    decref_handler
);

pub(crate) fn adjust_refcount(
    executor: &mut VmInterpretedExecutor,
    section_idx: usize,
    delta: i64,
) -> Result<u64, VmExecutionError> {
    let section = executor.heap_mut().section_mut(section_idx)?;
    let slice = section.bytes_n_with_offset_mut(size_of::<u64>(), REFCOUNT_OFFSET)?;
    let current: [u8; 8] = (&slice[..8])
        .try_into()
        .map_err(|_| VmExecutionError::NullPointerException)?;
    let count = (u64::from_be_bytes(current) as i64 + delta) as u64;
    slice[..8].copy_from_slice(&count.to_be_bytes());
    Ok(count)
}

pub fn incref_handler(
    executor: &mut VmInterpretedExecutor,
    args: IncRefArgs,
) -> Result<(), VmExecutionError> {
    let (reg_target,) = args;
    executor.perf_incref();
    let section_idx: u64 = executor.registers().get_value(reg_target)?;
    adjust_refcount(executor, section_idx as usize, 1)?;
    Ok(())
}

pub fn decref_handler(
    executor: &mut VmInterpretedExecutor,
    args: DecRefArgs,
) -> Result<(), VmExecutionError> {
    let (reg_target,) = args;
    executor.perf_decref();
    let root: u64 = executor.registers().get_value(reg_target)?;
    release_cascade(executor, root as usize)
}

/// Decrement the root's count and, when an object reaches zero, release the reference fields its
/// descriptor names before freeing it, cascading into them. Uses an explicit worklist rather than
/// native recursion so a long chain cannot overflow the host stack.
pub(crate) fn release_cascade(
    executor: &mut VmInterpretedExecutor,
    root: usize,
) -> Result<(), VmExecutionError> {
    let mut work = vec![root];
    while let Some(idx) = work.pop() {
        let count = adjust_refcount(executor, idx, -1)?;
        if count != 0 {
            continue;
        }

        // Gather the reference children (named by the descriptor) before freeing the parent.
        let desc_id = read_u64_at(executor, idx, DESCRIPTOR_OFFSET)? as usize;
        let (offsets, finalizer, array_elem_ref, is_map): (
            Vec<usize>,
            Option<u64>,
            Option<bool>,
            bool,
        ) = executor
            .descriptor(desc_id)
            .map(|d| {
                (
                    d.ref_field_offsets.iter().map(|o| *o as usize).collect(),
                    d.finalizer,
                    d.array_elem_ref,
                    d.is_map,
                )
            })
            .unwrap_or_default();

        // The Delete finalizer runs while the object is still alive, before any field release.
        if let Some(func_id) = finalizer {
            executor.invoke_finalizer(func_id, idx)?;
        }

        // Collect the reference children to release: a map traces every entry's key (a string) and,
        // when its values are references, each value, then frees its entries storage; an array traces
        // its inline elements (when they are references); a struct traces the named reference fields.
        let mut children = Vec::new();
        if is_map {
            let cap = read_u64_at(executor, idx, MAP_CAP_OFFSET)? as usize;
            let value_ref = read_u64_at(executor, idx, MAP_VALUE_REF_OFFSET)? != 0;
            let entries = read_u64_at(executor, idx, MAP_ENTRIES_OFFSET)? as usize;
            for i in 0..cap {
                let key = read_u64_at(executor, entries, i * 16)?;
                if key != MAP_EMPTY_KEY {
                    children.push(key as usize);
                    if value_ref {
                        children.push(read_u64_at(executor, entries, i * 16 + 8)? as usize);
                    }
                }
            }
            executor.heap_mut().free(entries)?;
        } else {
            match array_elem_ref {
                Some(true) => {
                    let len = read_u64_at(executor, idx, ARRAY_LENGTH_OFFSET)? as usize;
                    for i in 0..len {
                        children
                            .push(read_u64_at(executor, idx, ARRAY_DATA_OFFSET + i * 8)? as usize);
                    }
                }
                Some(false) => {}
                None => {
                    for off in offsets {
                        children.push(read_u64_at(executor, idx, off)? as usize);
                    }
                }
            }
        }

        executor.heap_mut().free(idx)?;
        work.extend(children);
    }
    Ok(())
}

define_instruction!(
    Memcpy,
    "Copies memory from a source heap section to a destination heap section.",
    [
        (reg_dest: RegisterType, "Register with destination section index"),
        (reg_dest_offset: RegisterType, "Offset in destination section"),
        (reg_src: RegisterType, "Register with source section index"),
        (reg_src_offset: RegisterType, "Offset in source section"),
        (reg_size: RegisterType, "Number of bytes to copy")
    ],
    [Memory],
    memcpy_handler
);

define_instruction!(
    MemSet,
    "Fills a heap section with a repeated byte value.",
    [
        (reg_ptr: RegisterType, "Register with section index to fill"),
        (reg_value: RegisterType, "Register with byte value to fill (only lowest 8 bits used)"),
        (reg_size: RegisterType, "Register with number of bytes to fill")
    ],
    [Memory],
    memset_handler
);

#[inline(always)]
pub fn allocate_handler(
    executor: &mut VmInterpretedExecutor,
    args: AllocateArgs,
) -> Result<(), VmExecutionError> {
    let (reg_target, reg_size) = args;

    let size: u64 = executor.registers().get_value(reg_size)?;
    let section_idx = executor.heap_mut().alloc(size as usize)?;

    debug!(
        "Allocate: Section with R{reg_size} ({size}) bytes, store pointer to R{reg_target} ({section_idx})"
    );

    executor
        .registers_mut()
        .set_value(reg_target, section_idx as u64)?;

    Ok(())
}

#[inline(always)]
pub fn deallocate_handler(
    executor: &mut VmInterpretedExecutor,
    args: DeallocateArgs,
) -> Result<(), VmExecutionError> {
    let (reg_target,) = args;

    let section_idx: u64 = executor.registers().get_value(reg_target)?;

    debug!("Deallocate: Section R{reg_target} ({section_idx})");

    executor.heap_mut().free(section_idx as usize)?;

    Ok(())
}

#[inline(always)]
pub fn memcpy_handler(
    executor: &mut VmInterpretedExecutor,
    args: MemcpyArgs,
) -> Result<(), VmExecutionError> {
    let (reg_dest, reg_dest_offset, reg_src, reg_src_offset, reg_size) = args;

    let dest_idx: u64 = executor.registers().get_value(reg_dest)?;
    let src_idx: u64 = executor.registers().get_value(reg_src)?;
    let dest_offset: u64 = executor.registers().get_value(reg_dest_offset)?;
    let src_offset: u64 = executor.registers().get_value(reg_src_offset)?;
    let size: u64 = executor.registers().get_value(reg_size)?;

    debug!(
        "Memcpy: Copy {size} bytes from section R{reg_src} ({src_idx}) with offset R{reg_src_offset} ({src_offset}) to section R{reg_dest} ({dest_idx}) with offset R{reg_dest_offset} ({dest_offset})"
    );

    let src = executor.heap().section(src_idx as usize)?;

    let src_bytes = src
        .bytes_n_with_offset(size as usize, src_offset as usize)?
        .to_vec();
    let dest = executor.heap_mut().section_mut(dest_idx as usize)?;

    let dest_bytes = dest.bytes_n_with_offset_mut(size as usize, dest_offset as usize)?;

    dest_bytes.copy_from_slice(&src_bytes);

    Ok(())
}

#[inline(always)]
pub fn memset_handler(
    executor: &mut VmInterpretedExecutor,
    args: MemSetArgs,
) -> Result<(), VmExecutionError> {
    let (reg_ptr, reg_value, reg_size) = args;

    let section_idx: u64 = executor.registers().get_value(reg_ptr)?;
    let value: u64 = executor.registers().get_value(reg_value)?;
    let size: u64 = executor.registers().get_value(reg_size)?;

    debug!(
        "MemSet: Fill section R{} ({}) with value 0x{:02X} for {} bytes",
        reg_ptr,
        section_idx,
        value & 0xFF,
        size
    );

    let section = executor.heap_mut().section_mut(section_idx as usize)?;
    let dest = section.bytes_n_mut(size as usize)?;

    dest.fill(value as u8);

    Ok(())
}

// todo tests
