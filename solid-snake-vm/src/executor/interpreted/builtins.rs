//! Native builtin functions, reached through `CallFn` with the builtin flag set rather than through
//! dedicated opcodes (see `plans/BUILTIN_FUNCS.md`). A native builtin does not push a call frame: it
//! reads its arguments from the caller frame's registers (R1 and up) and writes its result into R0,
//! exactly like an opcode handler, but dispatched through the registry below instead of the decoder.

use crate::executor::ext::VmExecutionError;
use crate::executor::interpreted::implimentation::{VmHeapExt, VmInterpretedExecutor, VmMemorySectionExt};
use crate::opcodes::BuiltinFn;

/// A native builtin handler. It reads its arguments from the caller frame's registers (R1 and up)
/// and the heap, writes its result into R0, and returns like an opcode handler. Function pointers
/// are `Copy`, which keeps dispatch borrow-clean: the handler is read out of the registry before
/// the call, so it never holds a borrow into the executor it is about to mutate.
pub type BuiltinHandler = fn(&mut VmInterpretedExecutor) -> Result<(), VmExecutionError>;

/// The executor's builtin table, indexed by builtin index (the id with `FUNC_BUILTIN_FLAG`
/// stripped). The core installs a default set at construction, and a host may add or override
/// handlers without editing the core, which is the pluggable-builtin seam. Internal to the crate:
/// a host reaches it only through `VmInterpretedExecutor::register_builtin`. See
/// `plans/BUILTIN_REGISTRY.md`.
#[derive(Clone)]
pub(crate) struct BuiltinRegistry {
    handlers: Vec<Option<BuiltinHandler>>,
}

impl BuiltinRegistry {
    /// The registry with every core builtin installed at its `BuiltinFn` index. `BuiltinFn` stays
    /// the shared compiler-and-VM source of truth for default ids, so registering here keeps the
    /// id ABI unchanged while moving dispatch off a hardcoded match. Each pair appears once, the
    /// same information the former match arm carried.
    pub(crate) fn with_defaults() -> Self {
        let mut registry = BuiltinRegistry {
            handlers: Vec::new(),
        };
        let defaults: &[(BuiltinFn, BuiltinHandler)] = &[
            (BuiltinFn::Write, builtin_write),
            (BuiltinFn::WriteStr, builtin_write_str),
            (BuiltinFn::WriteByte, builtin_write_byte),
            (BuiltinFn::ReadLine, builtin_read_line),
            (BuiltinFn::ReadInt, builtin_read_int),
            (BuiltinFn::ArrayLen, builtin_array_len),
            (BuiltinFn::ArrayGet, builtin_array_get),
            (BuiltinFn::ListGet, builtin_list_get),
            (BuiltinFn::ListPush, builtin_list_push),
            (BuiltinFn::ListPop, builtin_list_pop),
            (BuiltinFn::ListSet, builtin_list_set),
            (BuiltinFn::StrEq, builtin_str_eq),
            (BuiltinFn::MapNew, builtin_map_new),
            (BuiltinFn::MapSet, builtin_map_set),
            (BuiltinFn::MapGet, builtin_map_get),
            (BuiltinFn::MapHas, builtin_map_has),
            (BuiltinFn::MapLen, builtin_map_len),
            (BuiltinFn::StrByteAt, builtin_str_byte_at),
            (BuiltinFn::StrSubstring, builtin_str_substring),
            (BuiltinFn::IntToStr, builtin_int_to_str),
            (BuiltinFn::FloatToStr, builtin_float_to_str),
            (BuiltinFn::BoolToStr, builtin_bool_to_str),
            (BuiltinFn::ParseInt, builtin_parse_int),
            (BuiltinFn::Status, builtin_status),
            (BuiltinFn::FileOpen, builtin_file_open),
            (BuiltinFn::FileRead, builtin_file_read),
            (BuiltinFn::FileWrite, builtin_file_write),
            (BuiltinFn::FileClose, builtin_file_close),
            (BuiltinFn::FileExists, builtin_file_exists),
            (BuiltinFn::Poll, builtin_poll),
            (BuiltinFn::LastOp, builtin_last_op),
            (BuiltinFn::OpResultStr, builtin_op_result_str),
            (BuiltinFn::OpResultInt, builtin_op_result_int),
            (BuiltinFn::TcpListen, builtin_tcp_listen),
            (BuiltinFn::TcpAccept, builtin_tcp_accept),
            (BuiltinFn::TcpRecv, builtin_tcp_recv),
            (BuiltinFn::TcpSend, builtin_tcp_send),
            (BuiltinFn::TcpClose, builtin_tcp_close),
            (BuiltinFn::CtxNew, builtin_ctx_new),
            (BuiltinFn::CtxSwitch, builtin_ctx_switch),
            (BuiltinFn::CtxLive, builtin_ctx_live),
            (BuiltinFn::GlobalSet, builtin_global_set),
            (BuiltinFn::GlobalGet, builtin_global_get),
            (BuiltinFn::GlobalGetList, builtin_global_get_retained),
            (BuiltinFn::GlobalSetList, builtin_global_set_retained),
            (BuiltinFn::BufNew, builtin_buf_new),
            (BuiltinFn::BufPush, builtin_buf_push),
            (BuiltinFn::BufPushByte, builtin_buf_push_byte),
            (BuiltinFn::BufToStr, builtin_buf_to_str),
            (BuiltinFn::BufLen, builtin_buf_len),
            (BuiltinFn::ArrayClone, builtin_array_clone),
            (BuiltinFn::StrConcat2, builtin_str_concat2),
        ];
        for (builtin, handler) in defaults {
            // Every default index is distinct, so a collision here is a copy-paste mistake in the
            // list above, not an intentional override. Trip it in tests rather than silently
            // last-write-win. The host override path (`register`) stays permissive by design.
            debug_assert!(
                registry.get(builtin.index()).is_none(),
                "duplicate default builtin at index {}",
                builtin.index()
            );
            registry.register(builtin.index(), *handler);
        }
        registry
    }

    /// Install a handler at a builtin index, adding a new builtin or replacing a default. A host
    /// uses this to extend (indices at or above `BUILTIN_HOST_BASE`) or knowingly override a core
    /// builtin (a default index). See `plans/BUILTIN_REGISTRY.md`. A `u64` index that does not fit
    /// the platform's addressable table is rejected rather than truncated or overflowed, since only
    /// a stock 0-based index is ever a real builtin.
    pub(crate) fn register(&mut self, index: u64, handler: BuiltinHandler) {
        let Ok(index) = usize::try_from(index) else {
            return;
        };
        let Some(len) = index.checked_add(1) else {
            return;
        };
        if index >= self.handlers.len() {
            self.handlers.resize(len, None);
        }
        self.handlers[index] = Some(handler);
    }

    /// The handler at an index, if one is installed. A `u64` index wider than the platform's
    /// `usize` (reachable only from corrupt or adversarial bytecode on a 32-bit target such as
    /// wasm32) resolves to nothing rather than truncating into a valid slot, so a malformed builtin
    /// id always traps as invalid instead of wild-dispatching.
    #[inline(always)]
    pub(crate) fn get(&self, index: u64) -> Option<BuiltinHandler> {
        let index = usize::try_from(index).ok()?;
        self.handlers.get(index).copied().flatten()
    }
}

/// Dispatch a builtin by the index bits of its function id (the id with `FUNC_BUILTIN_FLAG`
/// stripped). The handler is read out of the executor's registry before the call so no borrow is
/// held across it. An index that names no installed builtin is an invalid call.
#[inline(always)]
pub fn dispatch_builtin(
    executor: &mut VmInterpretedExecutor,
    index: u64,
) -> Result<(), VmExecutionError> {
    match executor.builtin_handler(index) {
        Some(handler) => handler(executor),
        None => Err(VmExecutionError::InvalidFunctionId),
    }
}

/// `list_get`: return the element at R2 of the list in R1, in R0. The index is bounds-checked
/// against the list's logical length and read from its backing array.
fn builtin_list_get(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{
        ARRAY_DATA_OFFSET, GROWABLE_BACKING_OFFSET, GROWABLE_LEN_OFFSET,
    };
    let list = executor.registers().raw[1] as usize;
    let index = executor.registers().raw[2];
    let len = read_header_u64(executor, list, GROWABLE_LEN_OFFSET)?;
    if index >= len {
        return Err(VmExecutionError::InvalidMemoryAccess);
    }
    let backing = read_header_u64(executor, list, GROWABLE_BACKING_OFFSET)? as usize;
    let elem = read_header_u64(executor, backing, ARRAY_DATA_OFFSET + index as usize * 8)?;
    executor.registers_mut().raw[0] = elem;
    Ok(())
}

/// `list_push`: append the value in R2 to the list in R1, growing the backing array through the
/// shared stride-generic reserve (the list is the stride-8 user, see `plans/GROWABLE_BUFFER.md`).
/// A reference element is retained, since the list now holds it.
fn builtin_list_push(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{
        adjust_refcount, growable_reserve, ARRAY_DATA_OFFSET, ARRAY_LENGTH_OFFSET,
        DESCRIPTOR_OFFSET, GROWABLE_LEN_OFFSET,
    };
    let list = executor.registers().raw[1] as usize;
    let value = executor.registers().raw[2];

    let len = read_header_u64(executor, list, GROWABLE_LEN_OFFSET)? as usize;
    let backing = growable_reserve(executor, list, 1, 8)?;
    let backing_desc = read_header_u64(executor, backing, DESCRIPTOR_OFFSET)?;
    let elem_is_ref = executor
        .descriptor(backing_desc as usize)
        .and_then(|d| d.array_elem_ref)
        .unwrap_or(false);

    write_header_u64(executor, backing, ARRAY_DATA_OFFSET + len * 8, value)?;
    // The backing array's length tracks valid elements so element tracing stays correct.
    write_header_u64(executor, backing, ARRAY_LENGTH_OFFSET, (len + 1) as u64)?;
    if elem_is_ref {
        adjust_refcount(executor, value as usize, 1)?;
    }
    write_header_u64(executor, list, GROWABLE_LEN_OFFSET, (len + 1) as u64)?;
    Ok(())
}

/// `list_pop`: remove and return the last element of the list in R1, in R0. Ownership transfers to
/// the caller, so a reference element's count is unchanged (the list drops its reference as the
/// caller takes it). Popping an empty list traps.
fn builtin_list_pop(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{
        ARRAY_DATA_OFFSET, ARRAY_LENGTH_OFFSET, GROWABLE_BACKING_OFFSET, GROWABLE_LEN_OFFSET,
    };
    let list = executor.registers().raw[1] as usize;
    let len = read_header_u64(executor, list, GROWABLE_LEN_OFFSET)? as usize;
    if len == 0 {
        return Err(VmExecutionError::InvalidMemoryAccess);
    }
    let backing = read_header_u64(executor, list, GROWABLE_BACKING_OFFSET)? as usize;
    let elem = read_header_u64(executor, backing, ARRAY_DATA_OFFSET + (len - 1) * 8)?;
    // Shrink both lengths so the popped slot is no longer traced or freed with the list.
    write_header_u64(executor, list, GROWABLE_LEN_OFFSET, (len - 1) as u64)?;
    write_header_u64(executor, backing, ARRAY_LENGTH_OFFSET, (len - 1) as u64)?;
    executor.registers_mut().raw[0] = elem;
    Ok(())
}

/// `list_set`: set element R2 of the list in R1 to R3, bounds-checked. A reference element releases
/// the old value and retains the new one, so counts stay balanced.
fn builtin_list_set(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{
        adjust_refcount, release_cascade, ARRAY_DATA_OFFSET, DESCRIPTOR_OFFSET, GROWABLE_BACKING_OFFSET,
        GROWABLE_LEN_OFFSET,
    };
    let list = executor.registers().raw[1] as usize;
    let index = executor.registers().raw[2];
    let value = executor.registers().raw[3];
    let len = read_header_u64(executor, list, GROWABLE_LEN_OFFSET)?;
    if index >= len {
        return Err(VmExecutionError::InvalidMemoryAccess);
    }
    let backing = read_header_u64(executor, list, GROWABLE_BACKING_OFFSET)? as usize;
    let backing_desc = read_header_u64(executor, backing, DESCRIPTOR_OFFSET)?;
    let elem_is_ref = executor
        .descriptor(backing_desc as usize)
        .and_then(|d| d.array_elem_ref)
        .unwrap_or(false);
    let slot = ARRAY_DATA_OFFSET + index as usize * 8;
    if elem_is_ref {
        let old = read_header_u64(executor, backing, slot)?;
        // Retain the incoming value, then fully release the replaced one (a plain decrement would
        // not free it at zero, leaking it and its children).
        adjust_refcount(executor, value as usize, 1)?;
        write_header_u64(executor, backing, slot, value)?;
        release_cascade(executor, old as usize)?;
    } else {
        write_header_u64(executor, backing, slot, value)?;
    }
    Ok(())
}

/// `buf_new`: a new empty string buffer, the stride-1 growable (`plans/GROWABLE_BUFFER.md`).
/// R1 = the buffer object's descriptor id (a struct descriptor tracing the backing field), R2 =
/// the byte backing's descriptor id (a non-ref array descriptor, so freeing never traces bytes).
/// Both come from the compiler like `map_new`'s. Returns the buffer in R0. Capacity starts at
/// zero: the first append grows through the shared reserve.
fn builtin_buf_new(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{
        ARRAY_DATA_OFFSET, ARRAY_LENGTH_OFFSET, DESCRIPTOR_OFFSET, GROWABLE_BACKING_OFFSET,
        GROWABLE_CAP_OFFSET, GROWABLE_LEN_OFFSET, GROWABLE_HEADER_SIZE, REFCOUNT_OFFSET,
    };
    let buf_desc = executor.registers().raw[1];
    let backing_desc = executor.registers().raw[2];

    // Start the backing with a small capacity so the first append of a short string lands without a
    // reallocation. A zero-capacity backing would be allocated only for the first push's grow to
    // free it and allocate a real one, a guaranteed wasted allocation and free on every buffer. The
    // string buffer is stride 1, so capacity is a byte count.
    const INITIAL_CAP: usize = 16;
    let backing = executor.heap_mut().alloc(ARRAY_DATA_OFFSET + INITIAL_CAP)?;
    write_header_u64(executor, backing, DESCRIPTOR_OFFSET, backing_desc)?;
    write_header_u64(executor, backing, REFCOUNT_OFFSET, 1)?;
    write_header_u64(executor, backing, ARRAY_LENGTH_OFFSET, 0)?;

    let buf = executor.heap_mut().alloc(GROWABLE_HEADER_SIZE)?;
    write_header_u64(executor, buf, DESCRIPTOR_OFFSET, buf_desc)?;
    write_header_u64(executor, buf, REFCOUNT_OFFSET, 1)?;
    write_header_u64(executor, buf, GROWABLE_LEN_OFFSET, 0)?;
    write_header_u64(executor, buf, GROWABLE_CAP_OFFSET, INITIAL_CAP as u64)?;
    write_header_u64(executor, buf, GROWABLE_BACKING_OFFSET, backing as u64)?;
    executor.registers_mut().raw[0] = buf as u64;
    Ok(())
}

/// `buf_push`: append the bytes of the string in R2 to the buffer in R1. The string is only read;
/// the buffer owns a copy of its bytes, so no retain happens and the string's life is the
/// caller's business. Growth goes through the stride-generic reserve, so an append larger than
/// one doubling still reallocates once.
fn builtin_buf_push(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{
        growable_reserve, ARRAY_DATA_OFFSET, ARRAY_LENGTH_OFFSET, GROWABLE_LEN_OFFSET,
        STRING_BYTES_OFFSET, STRING_LENGTH_OFFSET,
    };
    let buf = executor.registers().raw[1] as usize;
    let s = executor.registers().raw[2] as usize;

    let n = read_header_u64(executor, s, STRING_LENGTH_OFFSET)? as usize;
    if n == 0 {
        return Ok(());
    }
    // Lifted out before the backing is borrowed mutably. The copy is the append itself, not an
    // extra: bytes move from the string into the buffer's storage exactly once.
    let bytes = executor
        .heap()
        .section(s)?
        .bytes_n_with_offset(n, STRING_BYTES_OFFSET)?
        .to_vec();

    let len = read_header_u64(executor, buf, GROWABLE_LEN_OFFSET)? as usize;
    let backing = growable_reserve(executor, buf, n, 1)?;
    executor
        .heap_mut()
        .section_mut(backing)?
        .bytes_n_with_offset_mut(n, ARRAY_DATA_OFFSET + len)?
        .copy_from_slice(&bytes);
    // The backing's length field mirrors the byte count. Nothing traces it (the backing is a
    // non-ref array), but keeping it true keeps the layout honest for inspection.
    write_header_u64(executor, backing, ARRAY_LENGTH_OFFSET, (len + n) as u64)?;
    write_header_u64(executor, buf, GROWABLE_LEN_OFFSET, (len + n) as u64)?;
    Ok(())
}

/// `buf_push_byte`: append the low byte of R2 to the buffer in R1. No allocation: the byte is
/// written straight into the backing after a one-element reserve. Byte in, not a byte view out.
fn builtin_buf_push_byte(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{
        growable_reserve, ARRAY_DATA_OFFSET, ARRAY_LENGTH_OFFSET, GROWABLE_LEN_OFFSET,
    };
    let buf = executor.registers().raw[1] as usize;
    let byte = executor.registers().raw[2] as u8;

    let len = read_header_u64(executor, buf, GROWABLE_LEN_OFFSET)? as usize;
    let backing = growable_reserve(executor, buf, 1, 1)?;
    executor
        .heap_mut()
        .section_mut(backing)?
        .bytes_n_with_offset_mut(1, ARRAY_DATA_OFFSET + len)?[0] = byte;
    write_header_u64(executor, backing, ARRAY_LENGTH_OFFSET, (len + 1) as u64)?;
    write_header_u64(executor, buf, GROWABLE_LEN_OFFSET, (len + 1) as u64)?;
    Ok(())
}

/// `buf_to_str`: the buffer's contents as a fresh immutable string in R0. The buffer is unchanged
/// and stays usable. Whole strings in, one string out: no byte-level view crosses the boundary.
fn builtin_buf_to_str(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{
        alloc_rc_string, ARRAY_DATA_OFFSET, GROWABLE_BACKING_OFFSET, GROWABLE_LEN_OFFSET,
    };
    let buf = executor.registers().raw[1] as usize;
    let len = read_header_u64(executor, buf, GROWABLE_LEN_OFFSET)? as usize;
    let backing = read_header_u64(executor, buf, GROWABLE_BACKING_OFFSET)? as usize;
    let bytes = if len == 0 {
        Vec::new()
    } else {
        executor
            .heap()
            .section(backing)?
            .bytes_n_with_offset(len, ARRAY_DATA_OFFSET)?
            .to_vec()
    };
    let out = alloc_rc_string(executor, &bytes)?;
    executor.registers_mut().raw[0] = out as u64;
    Ok(())
}

/// `str_concat2`: concatenate the strings in R1 and R2 into a fresh string in R0. The two-operand
/// fast path for string `+`: it allocates one result and copies both operands, rather than the
/// buffer object, backing, and finish allocation a general run needs. The operands are only read,
/// so neither is retained.
fn builtin_str_concat2(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{
        alloc_rc_string, STRING_BYTES_OFFSET, STRING_LENGTH_OFFSET,
    };
    let a = executor.registers().raw[1] as usize;
    let b = executor.registers().raw[2] as usize;
    let na = read_header_u64(executor, a, STRING_LENGTH_OFFSET)? as usize;
    let nb = read_header_u64(executor, b, STRING_LENGTH_OFFSET)? as usize;
    // Lift each operand's bytes out before the result section is borrowed mutably, then join them
    // into the single result allocation.
    let mut bytes = executor
        .heap()
        .section(a)?
        .bytes_n_with_offset(na, STRING_BYTES_OFFSET)?
        .to_vec();
    let b_bytes = executor
        .heap()
        .section(b)?
        .bytes_n_with_offset(nb, STRING_BYTES_OFFSET)?
        .to_vec();
    bytes.extend_from_slice(&b_bytes);
    let out = alloc_rc_string(executor, &bytes)?;
    executor.registers_mut().raw[0] = out as u64;
    Ok(())
}

/// `buf_len`: the buffer's current length in bytes, in R0.
fn builtin_buf_len(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::GROWABLE_LEN_OFFSET;
    let buf = executor.registers().raw[1] as usize;
    let len = read_header_u64(executor, buf, GROWABLE_LEN_OFFSET)?;
    executor.registers_mut().raw[0] = len;
    Ok(())
}

/// `array_clone`: a fresh array section holding a copy of the array in R1, in R0. Reference
/// elements are retained so the copy owns its own references independently of the source. Emitted
/// by `list(arr)` so the new list has a solely-owned backing: sharing the source array as the
/// backing would let a grow free a still-live array.
fn builtin_array_clone(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{
        adjust_refcount, ARRAY_DATA_OFFSET, ARRAY_LENGTH_OFFSET, DESCRIPTOR_OFFSET, REFCOUNT_OFFSET,
    };
    let src = executor.registers().raw[1] as usize;
    let n = read_header_u64(executor, src, ARRAY_LENGTH_OFFSET)? as usize;
    let desc = read_header_u64(executor, src, DESCRIPTOR_OFFSET)?;
    let elem_is_ref = executor
        .descriptor(desc as usize)
        .and_then(|d| d.array_elem_ref)
        .unwrap_or(false);

    let new = executor.heap_mut().alloc(ARRAY_DATA_OFFSET + n * 8)?;
    write_header_u64(executor, new, DESCRIPTOR_OFFSET, desc)?;
    write_header_u64(executor, new, REFCOUNT_OFFSET, 1)?;
    write_header_u64(executor, new, ARRAY_LENGTH_OFFSET, n as u64)?;
    // Copy the element bytes wholesale, then, for a reference element type, retain each copied
    // element so the clone holds its own count. The source keeps its counts, so both are balanced.
    for j in 0..n {
        let e = read_header_u64(executor, src, ARRAY_DATA_OFFSET + j * 8)?;
        write_header_u64(executor, new, ARRAY_DATA_OFFSET + j * 8, e)?;
    }
    if elem_is_ref {
        for j in 0..n {
            let e = read_header_u64(executor, new, ARRAY_DATA_OFFSET + j * 8)? as usize;
            adjust_refcount(executor, e, 1)?;
        }
    }
    executor.registers_mut().raw[0] = new as u64;
    Ok(())
}

/// FNV-1a hash of the bytes, for map key placement.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

const MAP_INITIAL_CAP: usize = 8;

/// Allocate a fresh open-addressing table of `cap` slots (two u64s each), every key slot marked
/// empty. Returns the section index.
fn alloc_map_entries(
    executor: &mut VmInterpretedExecutor,
    cap: usize,
) -> Result<usize, VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::MAP_EMPTY_KEY;
    let entries = executor.heap_mut().alloc(cap * 16)?;
    for i in 0..cap {
        write_header_u64(executor, entries, i * 16, MAP_EMPTY_KEY)?;
        write_header_u64(executor, entries, i * 16 + 8, 0)?;
    }
    Ok(entries)
}

/// Locate the slot for `key` in the `cap`-slot table at `entries`: the slot whose key equals `key`
/// by content, or the first empty slot. Returns `(slot, found)`.
fn map_probe(
    executor: &VmInterpretedExecutor,
    entries: usize,
    cap: usize,
    key: usize,
) -> Result<(usize, bool), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::MAP_EMPTY_KEY;
    let key_bytes = string_bytes(executor, key)?;
    let mask = cap - 1;
    let mut i = (fnv1a(&key_bytes) as usize) & mask;
    loop {
        let slot_key = read_header_u64(executor, entries, i * 16)?;
        if slot_key == MAP_EMPTY_KEY {
            return Ok((i, false));
        }
        if string_bytes(executor, slot_key as usize)? == key_bytes {
            return Ok((i, true));
        }
        i = (i + 1) & mask;
    }
}

/// Double the map's table and rehash its entries into it. Refcounts are unchanged: the same keys and
/// values move to new slots.
fn map_grow(executor: &mut VmInterpretedExecutor, map: usize) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{
        MAP_CAP_OFFSET, MAP_EMPTY_KEY, MAP_ENTRIES_OFFSET,
    };
    let old_cap = read_header_u64(executor, map, MAP_CAP_OFFSET)? as usize;
    let old_entries = read_header_u64(executor, map, MAP_ENTRIES_OFFSET)? as usize;
    let new_cap = old_cap * 2;
    let new_entries = alloc_map_entries(executor, new_cap)?;
    for i in 0..old_cap {
        let key = read_header_u64(executor, old_entries, i * 16)?;
        if key != MAP_EMPTY_KEY {
            let value = read_header_u64(executor, old_entries, i * 16 + 8)?;
            let (slot, _) = map_probe(executor, new_entries, new_cap, key as usize)?;
            write_header_u64(executor, new_entries, slot * 16, key)?;
            write_header_u64(executor, new_entries, slot * 16 + 8, value)?;
        }
    }
    executor.heap_mut().free(old_entries)?;
    write_header_u64(executor, map, MAP_CAP_OFFSET, new_cap as u64)?;
    write_header_u64(executor, map, MAP_ENTRIES_OFFSET, new_entries as u64)?;
    Ok(())
}

/// `map_new`: create an empty string-keyed map. R1 = 1 when values are references, R2 = the map
/// descriptor id. Returns the map in R0.
fn builtin_map_new(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{
        DESCRIPTOR_OFFSET, MAP_CAP_OFFSET, MAP_ENTRIES_OFFSET, MAP_OBJ_SIZE, MAP_SIZE_OFFSET,
        MAP_VALUE_REF_OFFSET, REFCOUNT_OFFSET,
    };
    let value_ref = executor.registers().raw[1];
    let desc_id = executor.registers().raw[2];
    let entries = alloc_map_entries(executor, MAP_INITIAL_CAP)?;
    let map = executor.heap_mut().alloc(MAP_OBJ_SIZE)?;
    write_header_u64(executor, map, DESCRIPTOR_OFFSET, desc_id)?;
    write_header_u64(executor, map, REFCOUNT_OFFSET, 1)?;
    write_header_u64(executor, map, MAP_SIZE_OFFSET, 0)?;
    write_header_u64(executor, map, MAP_CAP_OFFSET, MAP_INITIAL_CAP as u64)?;
    write_header_u64(executor, map, MAP_VALUE_REF_OFFSET, value_ref)?;
    write_header_u64(executor, map, MAP_ENTRIES_OFFSET, entries as u64)?;
    executor.registers_mut().raw[0] = map as u64;
    Ok(())
}

/// `map_set`: set the value for string key R2 in map R1 to R3. Retains the key and (for reference
/// values) the value, releasing a replaced value.
fn builtin_map_set(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{
        adjust_refcount, release_cascade, MAP_CAP_OFFSET, MAP_ENTRIES_OFFSET, MAP_SIZE_OFFSET,
        MAP_VALUE_REF_OFFSET,
    };
    let map = executor.registers().raw[1] as usize;
    let key = executor.registers().raw[2];
    let value = executor.registers().raw[3];
    let value_ref = read_header_u64(executor, map, MAP_VALUE_REF_OFFSET)? != 0;
    let size = read_header_u64(executor, map, MAP_SIZE_OFFSET)?;
    let cap = read_header_u64(executor, map, MAP_CAP_OFFSET)? as usize;
    let entries = read_header_u64(executor, map, MAP_ENTRIES_OFFSET)? as usize;
    let (slot, found) = map_probe(executor, entries, cap, key as usize)?;
    if found {
        if value_ref {
            let old = read_header_u64(executor, entries, slot * 16 + 8)?;
            adjust_refcount(executor, value as usize, 1)?;
            write_header_u64(executor, entries, slot * 16 + 8, value)?;
            release_cascade(executor, old as usize)?;
        } else {
            write_header_u64(executor, entries, slot * 16 + 8, value)?;
        }
        return Ok(());
    }
    // A new entry: the map now owns the key (always a string) and, for reference values, the value.
    adjust_refcount(executor, key as usize, 1)?;
    if value_ref {
        adjust_refcount(executor, value as usize, 1)?;
    }
    write_header_u64(executor, entries, slot * 16, key)?;
    write_header_u64(executor, entries, slot * 16 + 8, value)?;
    write_header_u64(executor, map, MAP_SIZE_OFFSET, size + 1)?;
    // Keep the load factor under about 0.7 by doubling when it would be exceeded.
    if (size + 1) as usize * 10 >= cap * 7 {
        map_grow(executor, map)?;
    }
    Ok(())
}

/// `map_get`: return the value for string key R2 in map R1, in R0. A missing key traps.
fn builtin_map_get(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{MAP_CAP_OFFSET, MAP_ENTRIES_OFFSET};
    let map = executor.registers().raw[1] as usize;
    let key = executor.registers().raw[2] as usize;
    let cap = read_header_u64(executor, map, MAP_CAP_OFFSET)? as usize;
    let entries = read_header_u64(executor, map, MAP_ENTRIES_OFFSET)? as usize;
    let (slot, found) = map_probe(executor, entries, cap, key)?;
    if !found {
        return Err(VmExecutionError::InvalidMemoryAccess);
    }
    let value = read_header_u64(executor, entries, slot * 16 + 8)?;
    executor.registers_mut().raw[0] = value;
    Ok(())
}

/// `map_has`: return 1 in R0 if map R1 has the string key R2, else 0.
fn builtin_map_has(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{MAP_CAP_OFFSET, MAP_ENTRIES_OFFSET};
    let map = executor.registers().raw[1] as usize;
    let key = executor.registers().raw[2] as usize;
    let cap = read_header_u64(executor, map, MAP_CAP_OFFSET)? as usize;
    let entries = read_header_u64(executor, map, MAP_ENTRIES_OFFSET)? as usize;
    let (_, found) = map_probe(executor, entries, cap, key)?;
    executor.registers_mut().raw[0] = found as u64;
    Ok(())
}

/// `map_len`: return the number of entries in map R1, in R0.
fn builtin_map_len(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::MAP_SIZE_OFFSET;
    let map = executor.registers().raw[1] as usize;
    let size = read_header_u64(executor, map, MAP_SIZE_OFFSET)?;
    executor.registers_mut().raw[0] = size;
    Ok(())
}

/// Write a u64 into a heap section at a byte offset.
fn write_header_u64(
    executor: &mut VmInterpretedExecutor,
    section: usize,
    offset: usize,
    value: u64,
) -> Result<(), VmExecutionError> {
    executor
        .heap_mut()
        .section_mut(section)?
        .bytes_n_with_offset_mut(size_of::<u64>(), offset)?
        .copy_from_slice(&value.to_be_bytes());
    Ok(())
}

/// `array_len`: return the element count from the array header (R1 = array section index) in R0.
fn builtin_array_len(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::ARRAY_LENGTH_OFFSET;
    let section = executor.registers().raw[1] as usize;
    let len = read_header_u64(executor, section, ARRAY_LENGTH_OFFSET)?;
    executor.registers_mut().raw[0] = len;
    Ok(())
}

/// `array_get`: return the element at R2 of the array in R1, in R0. An out-of-range index traps
/// rather than reading out of bounds.
fn builtin_array_get(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{ARRAY_DATA_OFFSET, ARRAY_LENGTH_OFFSET};
    let section = executor.registers().raw[1] as usize;
    let index = executor.registers().raw[2];
    let len = read_header_u64(executor, section, ARRAY_LENGTH_OFFSET)?;
    if index >= len {
        return Err(VmExecutionError::InvalidMemoryAccess);
    }
    let elem = read_header_u64(executor, section, ARRAY_DATA_OFFSET + index as usize * 8)?;
    executor.registers_mut().raw[0] = elem;
    Ok(())
}

/// Read a u64 from a heap section at a byte offset.
fn read_header_u64(
    executor: &VmInterpretedExecutor,
    section: usize,
    offset: usize,
) -> Result<u64, VmExecutionError> {
    let bytes = executor
        .heap()
        .section(section)?
        .bytes_n_with_offset(size_of::<u64>(), offset)?;
    Ok(u64::from_be_bytes(
        bytes
            .try_into()
            .map_err(|_| VmExecutionError::NullPointerException)?,
    ))
}

/// `write`: copy raw bytes to the output sink. R1 = heap section index, R2 = byte offset, R3 = byte
/// length. All output, including `print`, is built on this primitive.
fn builtin_write(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    let section_id = executor.registers().raw[1];
    let offset = executor.registers().raw[2];
    let length = executor.registers().raw[3];

    // Copy the bytes out so the heap borrow ends before writing to the mutably borrowed sink.
    let text = {
        let bytes = executor
            .heap()
            .section(section_id as usize)?
            .bytes_n_with_offset(length as usize, offset as usize)?;
        String::from_utf8_lossy(bytes).into_owned()
    };
    executor.write_output(&text);
    Ok(())
}

/// `write_str`: write the reference-counted string whose section index is in R1. The section carries
/// the object header, so the byte length is at `STRING_LENGTH_OFFSET` and the bytes at
/// `STRING_BYTES_OFFSET`.
fn builtin_write_str(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{
        STRING_BYTES_OFFSET, STRING_LENGTH_OFFSET,
    };

    let section_id = executor.registers().raw[1] as usize;
    let text = {
        let section = executor.heap().section(section_id)?;
        let len_bytes = section.bytes_n_with_offset(size_of::<u64>(), STRING_LENGTH_OFFSET)?;
        let len = u64::from_be_bytes(
            len_bytes
                .try_into()
                .map_err(|_| VmExecutionError::NullPointerException)?,
        ) as usize;
        let bytes = section.bytes_n_with_offset(len, STRING_BYTES_OFFSET)?;
        String::from_utf8_lossy(bytes).into_owned()
    };
    executor.write_output(&text);
    Ok(())
}

/// Allocate a fresh reference-counted string holding `text` and return its section index in R0. The
/// low-level conversion the number-to-string builtins share.
fn return_new_string(
    executor: &mut VmInterpretedExecutor,
    text: &str,
) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::alloc_rc_string;
    let section = alloc_rc_string(executor, text.as_bytes())?;
    executor.registers_mut().raw[0] = section as u64;
    Ok(())
}

/// `int_to_str`: format the signed integer in R1 as decimal and return a fresh string in R0.
fn builtin_int_to_str(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    let val = executor.registers().raw[1] as i64;
    return_new_string(executor, &val.to_string())
}

/// `float_to_str`: format the float in R1 (a whole value keeps a trailing `.0`, like the writer) and
/// return a fresh string in R0.
fn builtin_float_to_str(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    let val = f64::from_bits(executor.registers().raw[1]);
    let text = if val.is_finite() && val.fract() == 0.0 {
        format!("{val:.1}")
    } else {
        format!("{val}")
    };
    return_new_string(executor, &text)
}

/// `bool_to_str`: format the boolean in R1 as `true`/`false` and return a fresh string in R0.
fn builtin_bool_to_str(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    let text = if executor.registers().raw[1] != 0 {
        "true"
    } else {
        "false"
    };
    return_new_string(executor, text)
}

/// The bytes of a reference-counted string section, read from its length header and byte payload.
fn string_bytes(
    executor: &VmInterpretedExecutor,
    section_id: usize,
) -> Result<Vec<u8>, VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{
        STRING_BYTES_OFFSET, STRING_LENGTH_OFFSET,
    };
    let section = executor.heap().section(section_id)?;
    let len_bytes = section.bytes_n_with_offset(size_of::<u64>(), STRING_LENGTH_OFFSET)?;
    let len = u64::from_be_bytes(
        len_bytes
            .try_into()
            .map_err(|_| VmExecutionError::NullPointerException)?,
    ) as usize;
    let bytes = section.bytes_n_with_offset(len, STRING_BYTES_OFFSET)?;
    Ok(bytes.to_vec())
}

/// `str_byte_at`: return the byte at index R2 of the string in R1, in R0. An out-of-range index
/// traps rather than reading out of bounds.
fn builtin_str_byte_at(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{STRING_BYTES_OFFSET, STRING_LENGTH_OFFSET};
    let section = executor.registers().raw[1] as usize;
    let index = executor.registers().raw[2];
    let len = read_header_u64(executor, section, STRING_LENGTH_OFFSET)?;
    if index >= len {
        return Err(VmExecutionError::InvalidMemoryAccess);
    }
    let byte = executor
        .heap()
        .section(section)?
        .bytes_n_with_offset(1, STRING_BYTES_OFFSET + index as usize)?[0];
    executor.registers_mut().raw[0] = byte as u64;
    Ok(())
}

/// `str_substring`: return a fresh reference-counted string holding the bytes of the string in R1
/// from R2 (inclusive) to R3 (exclusive). Out-of-range or inverted bounds trap.
fn builtin_str_substring(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{
        alloc_rc_string, STRING_BYTES_OFFSET, STRING_LENGTH_OFFSET,
    };
    let section = executor.registers().raw[1] as usize;
    let start = executor.registers().raw[2] as usize;
    let end = executor.registers().raw[3] as usize;
    let len = read_header_u64(executor, section, STRING_LENGTH_OFFSET)? as usize;
    if start > end || end > len {
        return Err(VmExecutionError::InvalidMemoryAccess);
    }
    let bytes = executor
        .heap()
        .section(section)?
        .bytes_n_with_offset(end - start, STRING_BYTES_OFFSET + start)?
        .to_vec();
    let new = alloc_rc_string(executor, &bytes)?;
    executor.registers_mut().raw[0] = new as u64;
    Ok(())
}

/// `parse_int`: parse the decimal integer in the string R1 into R0, honoring a leading `-`. Sets the
/// recoverable status to 0 on success or 1 when the string is not a valid integer (empty, a lone `-`,
/// or a non-digit character). Does not trap; a fallible builtin per the status convention.
fn builtin_parse_int(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{STRING_BYTES_OFFSET, STRING_LENGTH_OFFSET};
    let section = executor.registers().raw[1] as usize;
    let len = read_header_u64(executor, section, STRING_LENGTH_OFFSET)? as usize;
    let bytes = executor
        .heap()
        .section(section)?
        .bytes_n_with_offset(len, STRING_BYTES_OFFSET)?
        .to_vec();

    let (negative, digits) = match bytes.split_first() {
        Some((b'-', rest)) => (true, rest),
        _ => (false, bytes.as_slice()),
    };
    let mut value: i64 = 0;
    let mut ok = !digits.is_empty();
    for &b in digits {
        if b.is_ascii_digit() {
            value = value.saturating_mul(10).saturating_add((b - b'0') as i64);
        } else {
            ok = false;
            break;
        }
    }
    if ok {
        executor.last_status = 0;
        executor.registers_mut().raw[0] = (if negative { -value } else { value }) as u64;
    } else {
        executor.last_status = 1;
        executor.registers_mut().raw[0] = 0;
    }
    Ok(())
}

/// `status`: return the recoverable status set by the last fallible builtin in R0 (0 = ok).
fn builtin_status(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    executor.registers_mut().raw[0] = executor.last_status as u64;
    Ok(())
}

/// The string a register's section holds, as an owned UTF-8 lossy copy. Shared by the file
/// builtins for path and content arguments.
fn owned_string_arg(
    executor: &VmInterpretedExecutor,
    register: usize,
) -> Result<String, VmExecutionError> {
    let section = executor.registers().raw[register] as usize;
    Ok(String::from_utf8_lossy(&string_bytes(executor, section)?).into_owned())
}

/// `file_open`: open the file named by the string in R1 with the mode in R2, yielding a handle in
/// R0. Fallible via the status convention, never traps.
fn builtin_file_open(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use super::handles::{HandleKind, IO_STATUS_OK};

    let path = owned_string_arg(executor, 1)?;
    let mode = executor.registers().raw[2] as i64;
    let (filesystem, handles) = executor.io_parts();
    let (handle, status) = match filesystem.open(&path, mode) {
        Ok(resource) => (handles.insert(HandleKind::File, resource), IO_STATUS_OK),
        Err(code) => (0, code),
    };
    executor.last_status = status;
    executor.registers_mut().raw[0] = handle as u64;
    Ok(())
}

/// `file_read`: read up to R2 bytes from the file handle in R1. On immediate completion, the
/// bytes land in R0 as a fresh string with status 0 (empty with status 0 is end of file). When the
/// backend reports Pending, an op is materialized, status is 1, the op handle is readable through
/// `__last_op`, and R0 holds an empty string that callers must ignore.
fn builtin_file_read(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::alloc_rc_string;
    use super::handles::{HandleKind, OpAction, Step, IO_STATUS_OK, IO_STATUS_PENDING};

    let handle = executor.registers().raw[1] as i64;
    let max = executor.registers().raw[2] as usize;
    let (_, handles) = executor.io_parts();
    let (bytes, status, op) = match handles.get_mut(handle, HandleKind::File) {
        Ok(resource) => match resource.read(max) {
            Ok(Step::Ready(bytes)) => (bytes, IO_STATUS_OK, 0),
            Ok(Step::Pending) | Ok(Step::PendingProgress) => {
                let op = handles.insert_op(handle, OpAction::FileRead { max });
                (Vec::new(), IO_STATUS_PENDING, op)
            }
            Err(code) => (Vec::new(), code, 0),
        },
        Err(code) => (Vec::new(), code, 0),
    };
    let section = alloc_rc_string(executor, &bytes)?;
    executor.last_status = status;
    executor.last_op = op;
    executor.registers_mut().raw[0] = section as u64;
    Ok(())
}

/// `file_write`: write the string in R2 to the file handle in R1. Byte count written in R0 on
/// immediate completion, or the Pending shape of `file_read`.
fn builtin_file_write(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use super::handles::{HandleKind, OpAction, Step, IO_STATUS_OK, IO_STATUS_PENDING};

    let handle = executor.registers().raw[1] as i64;
    let contents_section = executor.registers().raw[2] as usize;
    let contents = string_bytes(executor, contents_section)?;
    let (_, handles) = executor.io_parts();
    let (written, status, op) = match handles.get_mut(handle, HandleKind::File) {
        Ok(resource) => match resource.write(&contents) {
            Ok(Step::Ready(n)) => (n as u64, IO_STATUS_OK, 0),
            Ok(Step::Pending) | Ok(Step::PendingProgress) => {
                let op = handles.insert_op(handle, OpAction::FileWrite { data: contents });
                (0, IO_STATUS_PENDING, op)
            }
            Err(code) => (0, code, 0),
        },
        Err(code) => (0, code, 0),
    };
    executor.last_status = status;
    executor.last_op = op;
    executor.registers_mut().raw[0] = written;
    Ok(())
}

/// `last_op`: the op handle materialized by the last Pending I/O call, in R0. The sibling of
/// `__status`, read by the prelude immediately after a call reports Pending.
fn builtin_last_op(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    executor.registers_mut().raw[0] = executor.last_op as u64;
    Ok(())
}

/// `op_result_str`: consume the completed op in R1, returning its bytes as a fresh string in R0.
/// Fetching an incomplete, already-fetched, or wrong-typed op is a recoverable error with an empty
/// string.
fn builtin_op_result_str(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::alloc_rc_string;
    use super::handles::{OpOutcome, IO_STATUS_OK, IO_STATUS_OTHER};

    let op = executor.registers().raw[1] as i64;
    let (_, handles) = executor.io_parts();
    let (bytes, status) = match handles.take_op_outcome(op) {
        Ok(OpOutcome::Bytes(bytes)) => (bytes, IO_STATUS_OK),
        Ok(OpOutcome::Failed(code)) => (Vec::new(), code),
        Ok(OpOutcome::Count(_)) | Ok(OpOutcome::Handle(_)) => (Vec::new(), IO_STATUS_OTHER),
        Err(code) => (Vec::new(), code),
    };
    let section = alloc_rc_string(executor, &bytes)?;
    executor.last_status = status;
    executor.registers_mut().raw[0] = section as u64;
    Ok(())
}

/// `op_result_int`: consume the completed op in R1, returning its count in R0. The Int-typed
/// sibling of `op_result_str` for write-shaped ops.
fn builtin_op_result_int(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use super::handles::{OpOutcome, IO_STATUS_OK, IO_STATUS_OTHER};

    let op = executor.registers().raw[1] as i64;
    let (_, handles) = executor.io_parts();
    let (value, status) = match handles.take_op_outcome(op) {
        Ok(OpOutcome::Count(n)) => (n, IO_STATUS_OK),
        Ok(OpOutcome::Handle(h)) => (h as u64, IO_STATUS_OK),
        Ok(OpOutcome::Failed(code)) => (0, code),
        Ok(OpOutcome::Bytes(_)) => (0, IO_STATUS_OTHER),
        Err(code) => (0, code),
    };
    executor.last_status = status;
    executor.registers_mut().raw[0] = value;
    Ok(())
}

/// `file_close`: close the file handle in R1, killing the handle value forever. A virtual write
/// commits its buffer here. Closing a stale handle is a recoverable error, not a trap.
fn builtin_file_close(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use super::handles::{HandleKind, IO_STATUS_OK};

    let handle = executor.registers().raw[1] as i64;
    let (filesystem, handles) = executor.io_parts();
    let status = match handles.remove(handle, HandleKind::File) {
        Ok(resource) => {
            filesystem.close(resource);
            IO_STATUS_OK
        }
        Err(code) => code,
    };
    executor.last_status = status;
    executor.registers_mut().raw[0] = 0;
    Ok(())
}

/// `file_exists`: whether the file named by the string in R1 exists, as 0/1 in R0. Total, so it
/// leaves the recoverable status alone.
fn builtin_file_exists(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    let path = owned_string_arg(executor, 1)?;
    let (filesystem, _) = executor.io_parts();
    let exists = filesystem.exists(&path);
    executor.registers_mut().raw[0] = exists as u64;
    Ok(())
}

/// `poll`: wait until one of the *op* handles in the Int array in R1 completes, or the timeout in
/// R2 (milliseconds, negative = forever) elapses, returning the completed index in R0. The one
/// primitive that ever waits. Ops against inline backends complete on their first advance here; a
/// completion-shaped backend later parks in its completion queue instead. A completed op stays
/// completed until fetched, so draining is repolling with timeout 0. A stale or non-op handle in
/// the set, or an empty set, is a recoverable error. Timeout reports status 1.
fn builtin_poll(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::{
        ARRAY_DATA_OFFSET, GROWABLE_BACKING_OFFSET, GROWABLE_LEN_OFFSET,
    };
    use super::handles::{IO_STATUS_OK, IO_STATUS_OTHER, IO_STATUS_PENDING};

    // The op set is a List[Int]: walk its backing array within this one call. The backing is a
    // real array section whose length tracks the list's, and no reference to it escapes, so list
    // growth (which frees the old backing) cannot leave anything dangling.
    let list_section = executor.registers().raw[1] as usize;
    let len = read_header_u64(executor, list_section, GROWABLE_LEN_OFFSET)? as usize;
    let backing = read_header_u64(executor, list_section, GROWABLE_BACKING_OFFSET)? as usize;
    let mut ops = Vec::with_capacity(len);
    for i in 0..len {
        let value = read_header_u64(executor, backing, ARRAY_DATA_OFFSET + i * 8)? as i64;
        ops.push(value);
    }

    let timeout_ms = executor.registers().raw[2] as i64;
    let deadline = if timeout_ms < 0 {
        None
    } else {
        Some(std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms as u64))
    };

    let mut result: i64 = -1;
    let mut status = if ops.is_empty() {
        IO_STATUS_OTHER
    } else {
        IO_STATUS_PENDING
    };
    'wait: while !ops.is_empty() {
        // Advance every op: inline backends complete here, real sockets complete when the
        // underlying syscall stops reporting WouldBlock. A scripted op that consumed a pend has
        // progressed without completing, and another advance round can progress it further, so
        // the poller is only consulted when every op is genuinely stuck.
        let mut any_progress = false;
        for (index, &op) in ops.iter().enumerate() {
            let (network, table) = executor.net_parts();
            match super::handles::advance_op(table, network, op) {
                Ok(super::handles::Advance::Completed) => {
                    result = index as i64;
                    status = IO_STATUS_OK;
                    break 'wait;
                }
                Ok(super::handles::Advance::Progressed) => any_progress = true,
                Ok(super::handles::Advance::Stuck) => {}
                Err(code) => {
                    result = -1;
                    status = code;
                    break 'wait;
                }
            }
        }
        if any_progress {
            continue;
        }

        // Everything is stuck: park on the poller until a socket event or the deadline. A backend
        // with no poller cannot make outside progress, so report timeout instead of spinning.
        let wait_timeout = match deadline {
            None => None,
            Some(d) => {
                let now = std::time::Instant::now();
                if now >= d {
                    status = IO_STATUS_PENDING;
                    break 'wait;
                }
                Some(d - now)
            }
        };
        let (network, _) = executor.net_parts();
        if !network.wait(wait_timeout) {
            status = IO_STATUS_PENDING;
            break 'wait;
        }
    }
    executor.last_status = status;
    executor.registers_mut().raw[0] = result as u64;
    Ok(())
}

/// `tcp_listen`: bind a non-blocking listening socket on the port in R1, returning its handle in
/// R0 through the network capability. Fallible via the status convention.
fn builtin_tcp_listen(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use super::handles::{HandleKind, IO_STATUS_OK};

    let port = executor.registers().raw[1] as u16;
    let (network, handles) = executor.net_parts();
    let (handle, status) = match network.listen(port) {
        Ok(resource) => {
            let handle = handles.insert(HandleKind::Listener, resource);
            if let Ok(r) = handles.get_mut(handle, HandleKind::Listener) {
                network.register(handle, r);
            }
            (handle, IO_STATUS_OK)
        }
        Err(code) => (0, code),
    };
    executor.last_status = status;
    executor.registers_mut().raw[0] = handle as u64;
    Ok(())
}

/// `tcp_accept`: accept one connection from the listener in R1, returning its handle in R0, or
/// the Pending shape (op via `__last_op`, fetched with `__op_result_int`).
fn builtin_tcp_accept(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use super::handles::{HandleKind, OpAction, Step, IO_STATUS_OK, IO_STATUS_PENDING};

    let listener = executor.registers().raw[1] as i64;
    let (network, handles) = executor.net_parts();
    let (value, status, op) = match handles.get_mut(listener, HandleKind::Listener) {
        Ok(resource) => match resource.accept() {
            Ok(Step::Ready(conn)) => {
                let handle = handles.insert(HandleKind::Connection, conn);
                if let Ok(r) = handles.get_mut(handle, HandleKind::Connection) {
                    network.register(handle, r);
                }
                (handle as u64, IO_STATUS_OK, 0)
            }
            Ok(Step::Pending) | Ok(Step::PendingProgress) => {
                let op = handles.insert_op(listener, OpAction::Accept);
                (0, IO_STATUS_PENDING, op)
            }
            Err(code) => (0, code, 0),
        },
        Err(code) => (0, code, 0),
    };
    executor.last_status = status;
    executor.last_op = op;
    executor.registers_mut().raw[0] = value;
    Ok(())
}

/// `tcp_recv`: read up to R2 bytes from the connection in R1, the socket sibling of `file_read`.
/// An empty string with status 0 is a cleanly closed peer.
fn builtin_tcp_recv(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::alloc_rc_string;
    use super::handles::{HandleKind, OpAction, Step, IO_STATUS_OK, IO_STATUS_PENDING};

    let conn = executor.registers().raw[1] as i64;
    let max = executor.registers().raw[2] as usize;
    let (_, handles) = executor.net_parts();
    let (bytes, status, op) = match handles.get_mut(conn, HandleKind::Connection) {
        Ok(resource) => match resource.read(max) {
            Ok(Step::Ready(bytes)) => (bytes, IO_STATUS_OK, 0),
            Ok(Step::Pending) | Ok(Step::PendingProgress) => {
                let op = handles.insert_op(conn, OpAction::Recv { max });
                (Vec::new(), IO_STATUS_PENDING, op)
            }
            Err(code) => (Vec::new(), code, 0),
        },
        Err(code) => (Vec::new(), code, 0),
    };
    let section = alloc_rc_string(executor, &bytes)?;
    executor.last_status = status;
    executor.last_op = op;
    executor.registers_mut().raw[0] = section as u64;
    Ok(())
}

/// `tcp_send`: write the string in R2 to the connection in R1, the socket sibling of `file_write`.
fn builtin_tcp_send(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use super::handles::{HandleKind, OpAction, Step, IO_STATUS_OK, IO_STATUS_PENDING};

    let conn = executor.registers().raw[1] as i64;
    let contents_section = executor.registers().raw[2] as usize;
    let contents = string_bytes(executor, contents_section)?;
    let (_, handles) = executor.net_parts();
    let (written, status, op) = match handles.get_mut(conn, HandleKind::Connection) {
        Ok(resource) => match resource.write(&contents) {
            Ok(Step::Ready(n)) => (n as u64, IO_STATUS_OK, 0),
            Ok(Step::Pending) | Ok(Step::PendingProgress) => {
                let op = handles.insert_op(conn, OpAction::Send { data: contents });
                (0, IO_STATUS_PENDING, op)
            }
            Err(code) => (0, code, 0),
        },
        Err(code) => (0, code, 0),
    };
    executor.last_status = status;
    executor.last_op = op;
    executor.registers_mut().raw[0] = written;
    Ok(())
}

/// `tcp_close`: close the listener or connection in R1, deregistering it from the poller and
/// killing the handle. Fallible on a stale handle, never a trap.
fn builtin_tcp_close(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use super::handles::{HandleKind, IO_STATUS_OK};

    let handle = executor.registers().raw[1] as i64;
    let (network, handles) = executor.net_parts();
    let status = match handles
        .remove(handle, HandleKind::Connection)
        .or_else(|_| handles.remove(handle, HandleKind::Listener))
    {
        Ok(resource) => {
            network.close(resource);
            IO_STATUS_OK
        }
        Err(code) => code,
    };
    executor.last_status = status;
    executor.registers_mut().raw[0] = 0;
    Ok(())
}

/// `ctx_new`: create a coroutine context entering the function whose id is in R1, its arguments
/// seeded from R2 upward into the new context's R1.., returning the context handle in R0. The
/// spawn lowering emits retains for reference arguments, and the task's own return-path drops
/// release them, the same balance as an ordinary call.
fn builtin_ctx_new(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::implimentation::{CallFrame, CONTEXT_INITIAL_FRAMES};
    use super::handles::{HandleKind, Resource, SavedContext, IO_STATUS_OK, IO_STATUS_OTHER};

    let fn_id = executor.registers().raw[1] as usize;
    let (entry, nparams) = match (
        executor.function_entry(fn_id),
        executor.function_meta(fn_id).map(|m| m.nparams as usize),
    ) {
        (Some(entry), Some(n)) if n + 2 <= crate::executor::interpreted::implimentation::MAX_REGISTERS => {
            (entry, n)
        }
        // Only the spawn lowering produces this call, with a compiler-resolved function id, so a
        // failure here is a compiler bug: trap loudly rather than leaking the already-retained
        // arguments behind a silent status.
        _ => return Err(VmExecutionError::InvalidFunctionId),
    };

    let mut root = CallFrame::new();
    {
        let caller = executor.registers();
        root.registers.raw[1..1 + nparams].copy_from_slice(&caller.raw[2..2 + nparams]);
        root.registers.ptr[1..1 + nparams].copy_from_slice(&caller.ptr[2..2 + nparams]);
    }
    let mut frames = Vec::with_capacity(CONTEXT_INITIAL_FRAMES);
    frames.push(root);
    frames.resize(CONTEXT_INITIAL_FRAMES, CallFrame::new());

    let saved = SavedContext {
        frame_stack: frames,
        stack_top: 0,
        program_counter: entry,
    };
    let (_, handles) = executor.io_parts();
    let handle = handles.insert(HandleKind::Context, Resource::Context(Some(saved)));
    executor.last_status = IO_STATUS_OK;
    executor.registers_mut().raw[0] = handle as u64;
    Ok(())
}

/// `ctx_switch`: switch execution to the context in R1 (0 = main). On failure nothing is
/// disturbed and execution continues here with an error status.
fn builtin_ctx_switch(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use super::handles::IO_STATUS_OK;

    let target = executor.registers().raw[1] as i64;
    let status = match executor.switch_context(target) {
        Ok(()) => IO_STATUS_OK,
        Err(code) => code,
    };
    executor.last_status = status;
    // On a successful switch this writes R0 of the *resumed* context's current frame, which is
    // the frame that made its own switch call and treats R0 as clobbered, like any call return.
    executor.registers_mut().raw[0] = 0;
    Ok(())
}

/// `ctx_live`: whether the context in R1 has not finished, as 0/1 in R0.
fn builtin_ctx_live(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    let handle = executor.registers().raw[1] as i64;
    let live = executor.handles().is_live(handle);
    executor.registers_mut().raw[0] = live as u64;
    Ok(())
}

/// `global_set`: write R2 into global cell R1. Cells are plain words and never own references.
fn builtin_global_set(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use super::handles::{IO_STATUS_OK, IO_STATUS_OTHER};

    let slot = executor.registers().raw[1] as usize;
    let value = executor.registers().raw[2] as i64;
    executor.last_status = if executor.set_global_cell(slot, value) {
        IO_STATUS_OK
    } else {
        IO_STATUS_OTHER
    };
    executor.registers_mut().raw[0] = 0;
    Ok(())
}

/// `global_get`: read global cell R1 into R0. Also dispatched for the List-typed prelude
/// signature, which is a trusted cast over the same cell.
fn builtin_global_get(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use super::handles::{IO_STATUS_OK, IO_STATUS_OTHER};

    let slot = executor.registers().raw[1] as usize;
    let (value, status) = match executor.global_cell(slot) {
        Some(v) => (v, IO_STATUS_OK),
        None => (0, IO_STATUS_OTHER),
    };
    executor.last_status = status;
    executor.registers_mut().raw[0] = value as u64;
    Ok(())
}

/// `global_set` for a reference: the cell retains what it stores and keeps it alive for the rest
/// of the program. Single-init by design, so a cell can never silently drop or leak a previous
/// referent it would have had to release blindly.
fn builtin_global_set_retained(
    executor: &mut VmInterpretedExecutor,
) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::adjust_refcount;
    use super::handles::{IO_STATUS_OK, IO_STATUS_OTHER};

    let slot = executor.registers().raw[1] as usize;
    let section = executor.registers().raw[2] as i64;
    if slot < 64 && !executor.global_ref_occupied(slot) && executor.global_cell(slot).is_some() {
        adjust_refcount(executor, section as usize, 1)?;
        executor.set_global_cell(slot, section);
        executor.mark_global_ref(slot);
        executor.last_status = IO_STATUS_OK;
    } else {
        executor.last_status = IO_STATUS_OTHER;
    }
    executor.registers_mut().raw[0] = 0;
    Ok(())
}

/// `global_get` under a reference-typed compiler signature: the cell names a live heap section
/// (the caller's keep-alive contract), and the returned value is a fresh reference, so the count
/// goes up here and the caller's normal temp cleanup balances it.
fn builtin_global_get_retained(
    executor: &mut VmInterpretedExecutor,
) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::adjust_refcount;
    use super::handles::{IO_STATUS_OK, IO_STATUS_OTHER};

    let slot = executor.registers().raw[1] as usize;
    if executor.global_ref_occupied(slot) {
        let section = executor.global_cell(slot).unwrap_or(0);
        adjust_refcount(executor, section as usize, 1)?;
        executor.last_status = IO_STATUS_OK;
        executor.registers_mut().raw[0] = section as u64;
    } else {
        executor.last_status = IO_STATUS_OTHER;
        executor.registers_mut().raw[0] = 0;
    }
    Ok(())
}

/// `str_eq`: compare the strings in R1 and R2 by content, writing 1 to R0 if their bytes are equal
/// and 0 otherwise. String equality is by value, not heap identity, so a runtime-built string equals
/// an identical constant.
fn builtin_str_eq(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    let a = executor.registers().raw[1] as usize;
    let b = executor.registers().raw[2] as usize;
    let equal = string_bytes(executor, a)? == string_bytes(executor, b)?;
    executor.registers_mut().raw[0] = equal as u64;
    Ok(())
}

/// `write_byte`: write the single byte in the low bits of R1.
fn builtin_write_byte(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    let byte = executor.registers().raw[1] as u8;
    executor.write_output_byte(byte);
    Ok(())
}

/// `read_line`: read one line of input and return its reference-counted string section in R0. End of
/// input returns an empty string.
fn builtin_read_line(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    use crate::executor::interpreted::opcode_impl::memory::alloc_rc_string;

    let line = executor.read_input_line().unwrap_or_default();
    let section = alloc_rc_string(executor, &line)?;
    executor.registers_mut().raw[0] = section as u64;
    Ok(())
}

/// `read_int`: read one line, parse it as a signed integer, and return it in R0. A blank line, end of
/// input, or unparseable text yields 0. Parsing here is a documented native intermediate.
fn builtin_read_int(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
    let value = executor
        .read_input_line()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0);
    executor.registers_mut().raw[0] = value as u64;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::interpreted::implimentation::OutputSink;
    use crate::opcodes::{BuiltinFn, FUNC_BUILTIN_FLAG, NULL_FUNC_ID};

    #[test]
    fn write_builtin_copies_bytes_to_sink() {
        let mut vm = VmInterpretedExecutor::new(None);
        vm.set_output(OutputSink::Buffer(Vec::new()));

        let section = vm.heap_mut().alloc(2).unwrap();
        vm.heap_mut()
            .section_mut(section)
            .unwrap()
            .bytes_n_mut(2)
            .unwrap()
            .copy_from_slice(b"hi");

        // R1 = section, R2 = offset, R3 = length, the write calling convention.
        vm.registers_mut().raw[1] = section as u64;
        vm.registers_mut().raw[2] = 0;
        vm.registers_mut().raw[3] = 2;

        dispatch_builtin(&mut vm, BuiltinFn::Write as u64).unwrap();

        assert_eq!(vm.take_output(), b"hi");
    }

    #[test]
    fn read_int_builtin_parses_a_line_from_the_buffer() {
        use crate::executor::interpreted::implimentation::InputSource;
        let mut vm = VmInterpretedExecutor::new(None);
        vm.set_input(InputSource::Buffer {
            data: b"42\n7\n".to_vec(),
            pos: 0,
        });

        dispatch_builtin(&mut vm, BuiltinFn::ReadInt as u64).unwrap();
        assert_eq!(vm.registers().raw[0] as i64, 42);
        dispatch_builtin(&mut vm, BuiltinFn::ReadInt as u64).unwrap();
        assert_eq!(vm.registers().raw[0] as i64, 7);
        // End of input yields 0.
        dispatch_builtin(&mut vm, BuiltinFn::ReadInt as u64).unwrap();
        assert_eq!(vm.registers().raw[0] as i64, 0);
    }

    #[test]
    fn read_line_builtin_returns_an_rc_string_that_writes_back() {
        use crate::executor::interpreted::implimentation::{InputSource, OutputSink};
        let mut vm = VmInterpretedExecutor::new(None);
        vm.set_input(InputSource::Buffer {
            data: b"hello\n".to_vec(),
            pos: 0,
        });
        vm.set_output(OutputSink::Buffer(Vec::new()));

        // read_line returns the string section in R0; feeding it to write_str echoes it.
        dispatch_builtin(&mut vm, BuiltinFn::ReadLine as u64).unwrap();
        vm.registers_mut().raw[1] = vm.registers().raw[0];
        dispatch_builtin(&mut vm, BuiltinFn::WriteStr as u64).unwrap();
        assert_eq!(vm.take_output(), b"hello");
    }

    #[test]
    fn builtin_id_round_trips_through_the_flag() {
        let id = BuiltinFn::Write.id();
        assert_ne!(id & FUNC_BUILTIN_FLAG, 0);
        assert_eq!(BuiltinFn::from_index(id & !FUNC_BUILTIN_FLAG), Some(BuiltinFn::Write));
        assert_ne!(id, NULL_FUNC_ID);
    }

    /// A host-supplied builtin: writes a recognizable marker into R0. Being a plain `fn` (not a
    /// closure) is exactly the v1 handler contract.
    fn marker_builtin(executor: &mut VmInterpretedExecutor) -> Result<(), VmExecutionError> {
        executor.registers_mut().raw[0] = 0xABCD;
        Ok(())
    }

    #[test]
    fn host_can_register_a_new_builtin() {
        // The pluggable seam: a host installs a builtin at an index the default set does not use,
        // and dispatch reaches it. 9999 is far past the core range.
        let mut vm = VmInterpretedExecutor::new(None);
        assert!(
            vm.builtin_handler(9999).is_none(),
            "index must start unregistered"
        );
        vm.register_builtin(9999, marker_builtin);
        dispatch_builtin(&mut vm, 9999).expect("dispatch host builtin");
        assert_eq!(vm.registers().raw[0], 0xABCD);
    }

    #[test]
    fn host_can_override_a_default_builtin() {
        // Registering at an index the core already holds replaces it. `Status` normally writes the
        // last status (0 here) into R0, so the marker proves the override took, not the original.
        let mut vm = VmInterpretedExecutor::new(None);
        let index = BuiltinFn::Status.index();
        assert!(vm.builtin_handler(index).is_some(), "default must be present");
        vm.register_builtin(index, marker_builtin);
        dispatch_builtin(&mut vm, index).expect("dispatch overridden builtin");
        assert_eq!(vm.registers().raw[0], 0xABCD);
    }

    #[test]
    fn unregistered_index_is_an_invalid_call() {
        let mut vm = VmInterpretedExecutor::new(None);
        assert!(vm.builtin_handler(9998).is_none());
        assert!(matches!(
            dispatch_builtin(&mut vm, 9998),
            Err(VmExecutionError::InvalidFunctionId)
        ));
    }

    /// Descriptors for buffer tests: id 0 = the buffer object (a struct tracing its backing
    /// field), id 1 = the byte backing (a non-ref array, freed without tracing bytes).
    fn buffer_test_vm() -> VmInterpretedExecutor {
        use crate::executor::interpreted::implimentation::Descriptor;
        use crate::executor::interpreted::opcode_impl::memory::GROWABLE_BACKING_OFFSET;
        let mut vm = VmInterpretedExecutor::new(None);
        vm.set_descriptors(vec![
            Descriptor {
                size: 40,
                ref_field_offsets: vec![GROWABLE_BACKING_OFFSET as u32],
                finalizer: None,
                array_elem_ref: None,
                is_map: false,
            },
            Descriptor {
                size: 24,
                ref_field_offsets: vec![],
                finalizer: None,
                array_elem_ref: Some(false),
                is_map: false,
            },
        ]);
        vm
    }

    fn make_buf(vm: &mut VmInterpretedExecutor) -> usize {
        vm.registers_mut().raw[1] = 0;
        vm.registers_mut().raw[2] = 1;
        builtin_buf_new(vm).expect("buf_new");
        vm.registers().raw[0] as usize
    }

    fn push_str(vm: &mut VmInterpretedExecutor, buf: usize, s: &str) {
        use crate::executor::interpreted::opcode_impl::memory::alloc_rc_string;
        let sec = alloc_rc_string(vm, s.as_bytes()).expect("alloc string");
        vm.registers_mut().raw[1] = buf as u64;
        vm.registers_mut().raw[2] = sec as u64;
        builtin_buf_push(vm).expect("buf_push");
    }

    fn buf_string(vm: &mut VmInterpretedExecutor, buf: usize) -> String {
        use crate::executor::interpreted::opcode_impl::memory::{
            STRING_BYTES_OFFSET, STRING_LENGTH_OFFSET,
        };
        vm.registers_mut().raw[1] = buf as u64;
        builtin_buf_to_str(vm).expect("buf_to_str");
        let out = vm.registers().raw[0] as usize;
        let n = read_header_u64(vm, out, STRING_LENGTH_OFFSET).expect("len") as usize;
        let bytes = vm
            .heap()
            .section(out)
            .expect("section")
            .bytes_n_with_offset(n, STRING_BYTES_OFFSET)
            .expect("bytes")
            .to_vec();
        String::from_utf8(bytes).expect("utf8")
    }

    #[test]
    fn buffer_appends_across_growth_and_reads_back() {
        // Appends cross several doubling boundaries (cap 0 -> 4 -> ... ), including one append
        // larger than a single doubling, and the contents come back byte-identical in order.
        let mut vm = buffer_test_vm();
        let buf = make_buf(&mut vm);

        vm.registers_mut().raw[1] = buf as u64;
        builtin_buf_len(&mut vm).expect("len");
        assert_eq!(vm.registers().raw[0], 0);
        assert_eq!(buf_string(&mut vm, buf), "");

        push_str(&mut vm, buf, "he");
        push_str(&mut vm, buf, "llo");
        push_str(&mut vm, buf, ", ");
        // Far larger than the current capacity, must land in one reallocation.
        let big = "x".repeat(1000);
        push_str(&mut vm, buf, &big);
        push_str(&mut vm, buf, "!");

        vm.registers_mut().raw[1] = buf as u64;
        builtin_buf_len(&mut vm).expect("len");
        assert_eq!(vm.registers().raw[0] as usize, 7 + 1000 + 1);
        let expected = format!("hello, {big}!");
        assert_eq!(buf_string(&mut vm, buf), expected);
        // The buffer stays usable after to_str.
        push_str(&mut vm, buf, "?");
        assert_eq!(buf_string(&mut vm, buf), format!("{expected}?"));
    }

    #[test]
    fn buffer_release_frees_its_backing() {
        // The buffer's descriptor traces the backing field, so one release cascades to the
        // backing: both sections are gone afterwards, no leak and no double-free.
        use crate::executor::interpreted::opcode_impl::memory::{
            release_cascade, GROWABLE_BACKING_OFFSET,
        };
        let mut vm = buffer_test_vm();
        let buf = make_buf(&mut vm);
        push_str(&mut vm, buf, "grow me past the first backing");
        let backing =
            read_header_u64(&vm, buf, GROWABLE_BACKING_OFFSET).expect("backing") as usize;

        release_cascade(&mut vm, buf).expect("release");
        assert!(vm.heap().section(buf).is_err(), "buffer section must be freed");
        assert!(
            vm.heap().section(backing).is_err(),
            "backing section must be freed by the cascade"
        );
    }

    #[test]
    fn every_builtin_variant_resolves_to_a_handler() {
        // The former dispatch was an exhaustive match, so a new BuiltinFn variant without a
        // handler was a compile error. The registry is a hand-listed slice instead, so this test
        // is the replacement guardrail: every declared builtin id must resolve, or the compiler's
        // id set and the VM's handler set have drifted (a silent InvalidFunctionId at runtime).
        use strum::IntoEnumIterator;
        let vm = VmInterpretedExecutor::new(None);
        for builtin in BuiltinFn::iter() {
            assert!(
                vm.builtin_handler(builtin.index()).is_some(),
                "builtin {builtin:?} (index {}) has no registered handler",
                builtin.index()
            );
        }
    }

    #[test]
    fn a_too_wide_index_traps_instead_of_truncating() {
        // On a 32-bit target (wasm32) `index as usize` would truncate; a malformed id whose low
        // bits alias a valid index must still trap as invalid, never wild-dispatch. Guard holds on
        // 64-bit too: an index past usize resolves to nothing.
        let mut vm = VmInterpretedExecutor::new(None);
        let wide = (u32::MAX as u64) + 1 + BuiltinFn::Write.index();
        if usize::try_from(wide).is_err() {
            assert!(vm.builtin_handler(wide).is_none());
            assert!(matches!(
                dispatch_builtin(&mut vm, wide),
                Err(VmExecutionError::InvalidFunctionId)
            ));
        }
        // register rejects an unaddressable index rather than overflowing.
        vm.register_builtin(u64::MAX, marker_builtin);
        assert!(vm.builtin_handler(u64::MAX).is_none() || usize::try_from(u64::MAX).is_ok());
    }
}
