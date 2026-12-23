mod debug;
mod executor;
mod thread;
mod vm;

use issimo_gc::metrics::MemoryError;
use thiserror::Error;

use crate::meta_ops::{MetaCallError, MetaOperatorError};

pub(crate) use self::debug::string_error;

pub use self::{
    debug::Traceback,
    executor::{
        BadExecutorMode, CurrentThread, Execution, Executor, ExecutorInner, ExecutorMode,
        UpperLuaFrame,
    },
    thread::{BadThreadMode, OpenUpValue, Thread, ThreadInner, ThreadMode},
};

#[derive(Debug, Clone, Error)]
pub enum VMError {
    #[error("{}", if *.0 {
        "operation expects variable stack"
    } else {
        "unexpected variable stack during operation"
    })]
    ExpectedVariableStack(bool),
    #[error("Bad types for SetList op, expected table, integer, found {0}, {1}")]
    BadSetList(&'static str, &'static str),
    #[error("{0}")]
    BadCall(#[from] MetaCallError),
    #[error("{0}")]
    OperatorError(#[from] MetaOperatorError),
    #[error("_ENV upvalue is only allowed on top-level closure")]
    BadEnvUpValue,
    #[error("invalid types in for loop: {0}, {1}, and {2}")]
    BadForLoop(&'static str, &'static str, &'static str),
    #[error("bad 'for' {0} (number expected, got {1})")]
    BadForValue(&'static str, &'static str),
    #[error("'for' step is zero")]
    ForStepIsZero,
    /// The index of the constant with the name of the variable.
    #[error("variable got a non-closable value")]
    NotClosable(u16),
    #[error("tail call with variables that have to be closed")]
    CloseInTailCall,
    #[error("not enough memory")]
    OutOfMemory(#[from] MemoryError),
}

impl VMError {
    pub fn is_out_of_memory(&self) -> bool {
        matches!(
            self,
            VMError::OutOfMemory(_) | VMError::OperatorError(MetaOperatorError::OutOfMemory(_))
        )
    }
}
