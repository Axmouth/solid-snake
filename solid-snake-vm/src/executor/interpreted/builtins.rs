//! Native builtin functions, reached through `CallFn` with the builtin flag set rather than through
//! dedicated opcodes (see `plans/BUILTIN_FUNCS.md`). A native builtin does not push a call frame: it
//! reads its arguments from the caller frame's registers (R1 and up) and writes its result into R0,
//! exactly like an opcode handler, but dispatched through the registry below instead of the decoder.

use crate::executor::ext::VmExecutionError;
use crate::executor::interpreted::implimentation::{VmHeapExt, VmInterpretedExecutor, VmMemorySectionExt};
use crate::opcodes::BuiltinFn;

/// Dispatch a builtin by the index bits of its function id (the id with `FUNC_BUILTIN_FLAG`
/// stripped). An index that names no builtin is an invalid call.
#[inline(always)]
pub fn dispatch_builtin(
    executor: &mut VmInterpretedExecutor,
    index: u64,
) -> Result<(), VmExecutionError> {
    match BuiltinFn::from_index(index) {
        Some(BuiltinFn::Write) => builtin_write(executor),
        None => Err(VmExecutionError::InvalidFunctionId),
    }
}

/// `write`: copy raw bytes to the output sink. R1 = heap section index, R2 = byte offset, R3 = byte
/// length. This is the byte floor under all output, including `print`.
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
    fn builtin_id_round_trips_through_the_flag() {
        let id = BuiltinFn::Write.id();
        assert_ne!(id & FUNC_BUILTIN_FLAG, 0);
        assert_eq!(BuiltinFn::from_index(id & !FUNC_BUILTIN_FLAG), Some(BuiltinFn::Write));
        assert_ne!(id, NULL_FUNC_ID);
    }
}
