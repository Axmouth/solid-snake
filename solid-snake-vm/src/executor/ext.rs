use std::{error::Error, fmt};

use crate::opcodes::DecodedInstruction;

use super::interpreted::implimentation::VmInterpretedExecutor;

#[derive(Debug)]
pub enum VmExecutionError {
    InternalError(Box<dyn Error + Send + Sync>),
    StackOverflow,
    StackUnderflow,
    NullPointerException,
    SegmentationFault,
    InvalidOpCode,
    UnexpectedEOF,
    InvalidMemoryAccess,
    InvalidFunctionId,
}

impl Error for VmExecutionError {}

impl fmt::Display for VmExecutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VmExecutionError::InternalError(err) => write!(f, "Internal error: {}", err),
            VmExecutionError::StackOverflow => write!(f, "Stack overflow"),
            VmExecutionError::StackUnderflow => write!(f, "Stack underflow"),
            VmExecutionError::NullPointerException => write!(f, "Null Pointer Exception"),
            VmExecutionError::SegmentationFault => write!(f, "Segmantation Fault"),
            VmExecutionError::InvalidOpCode => write!(f, "Invalid OpCode"),
            VmExecutionError::UnexpectedEOF => write!(f, "Unexpected End of File"),
            VmExecutionError::InvalidMemoryAccess => write!(f, "Invalid memory access"),
            VmExecutionError::InvalidFunctionId => write!(f, "Invalid function id"),
        }
    }
}

pub trait VmExecutorExt {
    /// Decode and link the bytecode into the executor's own program (resolving jump and function
    /// targets to instruction indices). The executor owns the decoded program afterwards, so it can
    /// run it and re-enter it (a `Delete` finalizer during `DecRef`) without the program being
    /// passed back in.
    fn preprocess_bytecode(&mut self, bytecode: &[u8]) -> Result<(), VmExecutionError>;
    /// Run the program loaded by `preprocess_bytecode` from the start. May be called again to re-run.
    fn execute_processeded_bytecode(&mut self) -> Result<i64, VmExecutionError>;
    fn set_error(&mut self, error_code: i64);
}
