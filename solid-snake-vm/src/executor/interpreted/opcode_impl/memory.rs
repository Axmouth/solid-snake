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

/// Byte offset of the reference count within an object header. The descriptor id occupies the
/// first slot, the reference count the second; fields follow. Must match the compiler's
/// OBJECT_HEADER_SIZE layout.
pub const REFCOUNT_OFFSET: usize = 8;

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

fn adjust_refcount(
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
    let section_idx: u64 = executor.registers().get_value(reg_target)?;
    adjust_refcount(executor, section_idx as usize, 1)?;
    Ok(())
}

pub fn decref_handler(
    executor: &mut VmInterpretedExecutor,
    args: DecRefArgs,
) -> Result<(), VmExecutionError> {
    let (reg_target,) = args;
    let section_idx: u64 = executor.registers().get_value(reg_target)?;
    let count = adjust_refcount(executor, section_idx as usize, -1)?;
    if count == 0 {
        // Baseline: free the section. Reference-typed fields are not yet released recursively
        // (that needs the descriptor table), so objects they point at leak until then.
        executor.heap_mut().free(section_idx as usize)?;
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
