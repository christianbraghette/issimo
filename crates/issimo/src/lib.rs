#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

pub mod any;
pub mod app;
pub mod async_callback;
pub mod bytecode;
pub mod callback;
pub mod closure;
#[cfg(feature = "compiler")]
pub mod compiler;
pub mod constant;
pub mod conversion;
pub mod error;
pub mod finalizers;
pub mod fuel;
pub mod function;
pub mod interrupt;
pub mod lua;
pub mod meta_ops;
pub mod num;
pub mod opcode;
pub mod registry;
pub mod stack;
pub mod stash;
pub mod stdlib;
pub mod string;
pub mod string_utils;
pub mod table;
pub mod thread;
pub mod types;
pub mod userdata;
pub mod value;

pub use issimo_gc::metrics::MemoryError;

pub use self::{
    app::{App, AppScope},
    async_callback::{async_sequence, SequenceReturn},
    bytecode::BytecodeError,
    callback::{
        BoxSequence, Callback, CallbackFn, CallbackReturn, MessageHandler, Sequence, SequencePoll,
    },
    closure::{Closure, FunctionPrototype},
    constant::Constant,
    conversion::{FromMultiValue, FromValue, IntoMultiValue, IntoValue, Variadic},
    error::{Error, ExternError, RuntimeError, TypeError},
    fuel::Fuel,
    function::Function,
    interrupt::Interrupt,
    lua::{Context, Lua},
    meta_ops::MetaMethod,
    num::{Integer, Number},
    registry::{Registry, Singleton},
    stack::Stack,
    stash::{
        StashedCallback, StashedClosure, StashedError, StashedExecutor, StashedFunction,
        StashedString, StashedTable, StashedThread, StashedUserData, StashedValue,
    },
    string::String,
    table::Table,
    thread::{Execution, Executor, ExecutorMode, Thread, ThreadMode},
    userdata::UserData,
    value::Value,
};

#[cfg(feature = "compiler")]
pub use self::closure::CompilerError;
