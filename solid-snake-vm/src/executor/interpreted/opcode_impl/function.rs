use log::debug;

use crate::{
    define_instruction,
    executor::{
        ext::VmExecutionError,
        interpreted::{
            builtins::dispatch_builtin,
            implimentation::{CallFrame, INITIAL_FRAMES_CAPACITY, VmInterpretedExecutor},
        },
    },
    opcodes::{FUNC_BUILTIN_FLAG, NULL_FUNC_ID},
};

define_instruction!(
    CallFunction,
    "Calls a function at the specified bytecode address. Saves the return address and switches stack frame.",
    [
        (target: u64, "Bytecode address (offset) to jump to for the function")
    ],
    [ControlFlow, SideEffects],
    callfunction
);

define_instruction!(
    CallFn,
    "Calls a registered function by id (function table): copies the function's nparams argument registers (R1..) into the new frame, saves the return address, and jumps to the function's entry.",
    [(func_id: u64, "Function id (index into the function table)")],
    [ControlFlow, SideEffects],
    callfn
);

define_instruction!(
    Return,
    "Returns from the current function by restoring the previous frame and program counter.",
    [],
    [ControlFlow, SideEffects],
    funcreturn
);

define_instruction!(
    Halt,
    "Halts execution of the virtual machine immediately.",
    [(exit_code: i64, "Exit code for the VM (default is 0)")],
    [ControlFlow, SideEffects],
    halt
);


/// How many frames are added (or removed) when the frame stack grows or shrinks on demand. At
/// ~2 KiB per frame this grows the stack in roughly 2 MiB steps. Was 2^16 (~128 MiB per step),
/// far larger than any realistic call depth needs.
pub const FRAME_ALLOCATION_CHUNK: usize = 1024;

#[inline(always)]
pub fn callfunction(
    executor: &mut VmInterpretedExecutor,
    args: CallFunctionArgs,
) -> Result<(), VmExecutionError> {
    let (target,) = args;

    debug!("CallFunction: To {target}");

    if executor.frame_stack.len() >= executor.get_max_stack_depth() {
        return Err(VmExecutionError::StackOverflow);
    }

    let old_stack_top = executor.stack_top;

    executor.stack_top += 1;

    if executor.stack_top >= executor.frame_stack.len() - 1 {
        executor.frame_stack.resize(
            executor.frame_stack.len() + FRAME_ALLOCATION_CHUNK,
            CallFrame::new(),
        );
    }

    executor.frame_stack[executor.stack_top].return_address =
        executor.get_program_counter()? as u64;

    let (lower, upper) = executor.frame_stack.split_at_mut(executor.stack_top);
    let old_frame = &lower[old_stack_top];
    let new_frame = &mut upper[0];

    // Copy return argument(s)
    new_frame.registers.raw[1..4].copy_from_slice(&old_frame.registers.raw[1..4]);
    new_frame.registers.ptr[1..4].copy_from_slice(&old_frame.registers.ptr[1..4]);

    executor.set_program_counter(target as usize)?;

    Ok(())
}

#[inline(always)]
pub fn callfn(
    executor: &mut VmInterpretedExecutor,
    args: CallFnArgs,
) -> Result<(), VmExecutionError> {
    let (func_id,) = args;

    // A builtin or host function rides this same opcode, selected by the top id bit. It runs in the
    // caller's frame (no frame push), reading args from R1.. and writing R0. See plans/BUILTIN_FUNCS.
    if func_id == NULL_FUNC_ID {
        return Err(VmExecutionError::InvalidFunctionId);
    }
    if func_id & FUNC_BUILTIN_FLAG != 0 {
        return dispatch_builtin(executor, func_id & !FUNC_BUILTIN_FLAG);
    }

    let func_id = func_id as usize;

    let meta = executor
        .function_meta(func_id)
        .ok_or(VmExecutionError::InvalidFunctionId)?;
    let entry = executor
        .function_entry(func_id)
        .ok_or(VmExecutionError::InvalidFunctionId)?;

    debug!(
        "CallFn: id {func_id} -> entry {entry} (nparams {})",
        meta.nparams
    );

    if executor.frame_stack.len() >= executor.get_max_stack_depth() {
        return Err(VmExecutionError::StackOverflow);
    }

    let old_stack_top = executor.stack_top;
    executor.stack_top += 1;

    if executor.stack_top >= executor.frame_stack.len() - 1 {
        executor.frame_stack.resize(
            executor.frame_stack.len() + FRAME_ALLOCATION_CHUNK,
            CallFrame::new(),
        );
    }

    executor.frame_stack[executor.stack_top].return_address =
        executor.get_program_counter()? as u64;

    let (lower, upper) = executor.frame_stack.split_at_mut(executor.stack_top);
    let old_frame = &lower[old_stack_top];
    let new_frame = &mut upper[0];

    // Copy exactly nparams argument registers (R1..=Rnparams) into the callee frame.
    let n = meta.nparams as usize;
    new_frame.registers.raw[1..1 + n].copy_from_slice(&old_frame.registers.raw[1..1 + n]);
    new_frame.registers.ptr[1..1 + n].copy_from_slice(&old_frame.registers.ptr[1..1 + n]);

    executor.set_program_counter(entry)?;

    Ok(())
}

#[inline(always)]
pub fn funcreturn(
    executor: &mut VmInterpretedExecutor,
    _: ReturnArgs,
) -> Result<(), VmExecutionError> {
    if executor.stack_top == 0 {
        // A coroutine context's root function returned: the task is finished, control goes home
        // to context zero. Main underflowing stays the error it always was.
        if executor.current_ctx != 0 {
            return executor.finish_current_context();
        }
        return Err(VmExecutionError::StackUnderflow);
    }

    debug!(
        "Return: From {} to {}",
        executor.get_program_counter()?,
        executor.frame_stack[executor.stack_top].return_address
    );

    let old_stack_top = executor.stack_top; // 5 | 1
    executor.stack_top -= 1; // 4 | 0

    if executor.stack_top + FRAME_ALLOCATION_CHUNK * 2 <= executor.frame_stack.len()
        && executor.frame_stack.len() > INITIAL_FRAMES_CAPACITY + FRAME_ALLOCATION_CHUNK * 2
    {
        // Release one chunk, keeping at least a chunk of headroom above the current top.
        executor.frame_stack.resize(
            executor.frame_stack.len() - FRAME_ALLOCATION_CHUNK,
            CallFrame::new(),
        );
    }

    let (lower, upper) = executor.frame_stack.split_at_mut(old_stack_top); // [0, 5) - [5, len] | [0, 1) - [1, len]
    let new_frame = &mut lower[old_stack_top - 1]; // 0
    let old_frame = &upper[0]; // 1

    // Copy return value(s)
    new_frame.registers.raw[0] = old_frame.registers.raw[0];
    new_frame.registers.ptr[0] = old_frame.registers.ptr[0];

    let return_target = executor.frame_stack[old_stack_top].return_address as usize;

    executor.set_program_counter(return_target)?;

    Ok(())
}

#[inline(always)]
pub fn halt(
    _executor: &mut VmInterpretedExecutor,
    args: HaltArgs,
) -> Result<(), VmExecutionError> {
    let (_exit_code,) = args;
    debug!("Halt");

    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::{R, define_vm_program_test, executor::ext::VmExecutionError};

    // TODO: test for function call with arguments and return values

    #[test]
    fn function_call_and_return() {
        use crate::executor::interpreted::opcode_impl::all::*;

        crate::asm_internal::VmProgramTest::new()
            .with_program(vec![
                LoadImmediateI64Instruction::encode((R!(1), 5i64)), // R1 = 5
                CallFunctionInstruction::encode((31u64,)),          // Call function at offset 31
                HaltInstruction::encode((0,)),
                // function "func" at offset 31
                IncrementU8Instruction::encode((R!(1), 1u8)), // R1 += 1 --> 6
                MoveI64Instruction::encode((R!(0), R!(1))),   // R0 = R1
                ReturnInstruction::encode(()),
            ])
            .expect_register(R!(0), 6i64)
            .run()
            .unwrap();
    }

    #[test]
    fn call_fn_by_id_with_registry() {
        use crate::executor::interpreted::implimentation::FunctionMeta;
        use crate::executor::interpreted::opcode_impl::all::*;

        // main: LoadImmediateI64 (11 bytes) + CallFn (10) + Halt (10) => function 0 at offset 31.
        let mut test = crate::asm_internal::VmProgramTest::new();
        test.vm_mut().set_functions(vec![FunctionMeta {
            entry: 31,
            nparams: 1,
            nlocals: 0,
        }]);

        test.with_program(vec![
            LoadImmediateI64Instruction::encode((R!(1), 5i64)), // R1 = 5
            CallFnInstruction::encode((0u64,)),                 // call function 0
            HaltInstruction::encode((0,)),
            // function 0: reads its arg in R1, returns arg + 1 in R0
            IncrementU8Instruction::encode((R!(1), 1u8)), // R1 += 1 -> 6
            MoveI64Instruction::encode((R!(0), R!(1))),   // R0 = R1
            ReturnInstruction::encode(()),
        ])
        .expect_register(R!(0), 6i64)
        .run()
        .unwrap();
    }

    #[test]
    fn call_fn_invalid_id_errors() {
        use crate::executor::interpreted::opcode_impl::all::*;

        let err = crate::asm_internal::VmProgramTest::new()
            .with_program(vec![
                CallFnInstruction::encode((0u64,)), // no functions registered
                HaltInstruction::encode((0,)),
            ])
            .run()
            .unwrap_err();
        assert!(matches!(err, VmExecutionError::InvalidFunctionId));
    }

    #[test]
    fn stack_underflow() {
        use crate::executor::interpreted::opcode_impl::all::*;

        let err = crate::asm_internal::VmProgramTest::new()
            .with_program(vec![
                ReturnInstruction::encode(()), // Return immediately, no call
            ])
            .run()
            .unwrap_err();
        assert!(matches!(err, VmExecutionError::StackUnderflow))
    }

    #[test]
    fn stack_overflow_manual() {
        use crate::asm_internal::VmProgramTest;
        use crate::executor::interpreted::opcode_impl::all::*;

        let mut test = VmProgramTest::new();
        let vm = test.vm_mut();

        // Artificially make frame stack max out
        vm.frame_stack.resize(
            vm.get_max_stack_depth(),
            crate::executor::interpreted::implimentation::CallFrame::new(),
        );
        vm.stack_top = vm.frame_stack.len() - 1;

        let err = test
            .with_program(vec![
                CallFunctionInstruction::encode((0u64,)), // Any address, doesn't matter
            ])
            .run()
            .unwrap_err();

        assert!(matches!(err, VmExecutionError::StackOverflow))
    }

    define_vm_program_test!(
        stack_underflow_test,
        program => [
            ReturnInstruction::encode(())
        ],
        expect_fail => VmExecutionError::StackUnderflow,
    );
}
