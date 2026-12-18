use alloc::string::{String as StdString, ToString};
use core::{error::Error as StdError, fmt};

// Some small microcontrollers (like the ESP32-C3) do not have atomic compare and swap.
#[cfg(target_has_atomic = "ptr")]
use alloc::sync::Arc;
#[cfg(not(target_has_atomic = "ptr"))]
use portable_atomic_util::Arc;

use issimo_gc::{metrics::MemoryError, Collect, Gc, Rootable};
use thiserror::Error;

use crate::{
    num::display_number, Callback, CallbackReturn, Context, FromValue, Function, Integer,
    IntoValue, MetaMethod, Number, Singleton, Table, UserData, Value,
};

/// A Lua value does not have the type that is expected by Rust code.
///
/// If a callback fails with this error, Lua code sees a message like `bad argument #1 to 'insert'
/// (table expected, got nil)`.
#[derive(Debug, Clone, Copy)]
pub struct TypeError {
    /// The index of the argument, starting from 1, or 0 if this is not about an argument.
    pub argument: u8,
    /// Empty if `found` is already the entire description of the error.
    pub expected: &'static str,
    pub found: &'static str,
}

impl StdError for TypeError {}

impl fmt::Display for TypeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.expected.is_empty() {
            f.write_str(self.found)
        } else {
            write!(f, "{} expected, got {}", self.expected, self.found)
        }
    }
}

impl TypeError {
    pub fn new(expected: &'static str, found: &'static str) -> Self {
        Self {
            argument: 0,
            expected,
            found,
        }
    }

    /// An error about the value of an argument, and not about its type.
    pub fn invalid_argument(argument: u8, message: &'static str) -> Self {
        Self {
            argument,
            expected: "",
            found: message,
        }
    }

    pub fn with_argument(mut self, argument: u8) -> Self {
        self.argument = argument;
        self
    }
}

/// A simple error message.
///
/// Like with `luaL_error` in PUC-Rio Lua, Lua code sees it as a string that starts with the position from
/// where the callback has been called.
#[derive(Debug, Clone, Copy, Error)]
#[error("{0}")]
pub struct ErrorMessage(pub &'static str);

/// An error raised directly from Lua which contains a Lua value.
///
/// Any [`Value`] can be raised as an error and it will be contained here.
#[derive(Debug, Copy, Clone, Collect)]
#[collect(no_drop)]
pub struct LuaError<'gc>(pub Value<'gc>);

impl<'gc> fmt::Display for LuaError<'gc> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.display())
    }
}

impl<'gc> From<Value<'gc>> for LuaError<'gc> {
    fn from(error: Value<'gc>) -> Self {
        LuaError(error)
    }
}

impl<'gc> LuaError<'gc> {
    pub fn to_extern(self) -> ExternLuaError {
        self.into()
    }
}

/// A [`LuaError`] that is not bound to the GC context.
///
/// All primitive values (nil, booleans, integers, numbers) are represented here exactly. Strings
/// are converted *lossily* into normal Rust strings. Tables, functions, threads, and userdata are
/// stored in their *raw pointer* form.
#[derive(Debug, Clone, Error)]
pub enum ExternLuaError {
    #[error("nil")]
    Nil,
    #[error("{0}")]
    Boolean(bool),
    #[error("{0}")]
    Integer(Integer),
    #[error("{}", display_number(*.0))]
    Number(Number),
    #[error("{0}")]
    String(StdString),
    #[error("table: {0:p}")]
    Table(*const ()),
    #[error("function: {0:p}")]
    Function(*const ()),
    #[error("thread: {0:p}")]
    Thread(*const ()),
    #[error("userdata: {0:p}")]
    UserData(*const ()),
}

impl<'gc> From<LuaError<'gc>> for ExternLuaError {
    fn from(error: LuaError<'gc>) -> Self {
        match error.0 {
            Value::Nil => ExternLuaError::Nil,
            Value::Boolean(b) => ExternLuaError::Boolean(b),
            Value::Integer(i) => ExternLuaError::Integer(i),
            Value::Number(n) => ExternLuaError::Number(n),
            Value::String(s) => ExternLuaError::String(s.display_lossy().to_string()),
            Value::Table(t) => ExternLuaError::Table(Gc::id(t.into_inner())),
            Value::Function(Function::Callback(c)) => {
                ExternLuaError::Function(Gc::id(c.into_inner()))
            }
            Value::Function(Function::Closure(c)) => {
                ExternLuaError::Function(Gc::id(c.into_inner()))
            }
            Value::Thread(t) => ExternLuaError::Thread(Gc::id(t.into_inner())),
            Value::UserData(u) => ExternLuaError::UserData(Gc::id(u.into_inner())),
        }
    }
}

// SAFETY: The pointers in `ExternLuaError` are not actually dereferenced at all, they are purely
// informational.
unsafe impl Send for ExternLuaError {}
unsafe impl Sync for ExternLuaError {}

/// A shareable, dynamically typed wrapper around a normal Rust error.
///
/// Rust errors can be caught and re-raised through Lua which allows for unrestricted sharing, so
/// this type contains its error inside an `Arc` pointer to allow for this.
#[derive(Debug, Clone, Collect)]
#[collect(require_static)]
pub struct RuntimeError(pub Arc<anyhow::Error>);

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<E: Into<anyhow::Error>> From<E> for RuntimeError {
    fn from(err: E) -> Self {
        Self::new(err)
    }
}

impl RuntimeError {
    pub fn new(err: impl Into<anyhow::Error>) -> Self {
        Self(Arc::new(err.into()))
    }

    pub fn root_cause(&self) -> &(dyn StdError + 'static) {
        self.0.root_cause()
    }

    /// Returns true if this error was caused by not having enough memory.
    pub fn is_out_of_memory(&self) -> bool {
        self.0.chain().any(|err| err.is::<MemoryError>())
    }

    pub fn is<E>(&self) -> bool
    where
        E: fmt::Display + fmt::Debug + Send + Sync + 'static,
    {
        self.0.is::<E>()
    }

    pub fn downcast<E>(&self) -> Option<&E>
    where
        E: fmt::Display + fmt::Debug + Send + Sync + 'static,
    {
        self.0.downcast_ref::<E>()
    }
}

impl AsRef<dyn StdError + 'static> for RuntimeError {
    fn as_ref(&self) -> &(dyn StdError + 'static) {
        (*self.0).as_ref()
    }
}

/// An error that can be raised from Lua code.
///
/// This can be either a [`LuaError`] containing a Lua [`Value`], or a [`RuntimeError`] containing a
/// Rust error.
#[derive(Debug, Clone, Collect)]
#[collect(no_drop)]
pub enum Error<'gc> {
    Lua(LuaError<'gc>),
    Runtime(RuntimeError),
}

impl<'gc> fmt::Display for Error<'gc> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Lua(err) => write!(f, "lua error: {err}"),
            Error::Runtime(err) => write!(f, "runtime error: {err:#}"),
        }
    }
}

impl<'gc> From<Value<'gc>> for Error<'gc> {
    fn from(value: Value<'gc>) -> Self {
        Self::from_value(value)
    }
}

impl<'gc> From<LuaError<'gc>> for Error<'gc> {
    fn from(error: LuaError<'gc>) -> Self {
        Self::Lua(error)
    }
}

impl<'gc> From<RuntimeError> for Error<'gc> {
    fn from(error: RuntimeError) -> Self {
        Self::Runtime(error)
    }
}

impl<'gc, E: Into<anyhow::Error>> From<E> for Error<'gc> {
    fn from(error: E) -> Self {
        Self::Runtime(RuntimeError::new(error))
    }
}

impl<'gc> Error<'gc> {
    /// The value of out of memory errors that have been caught by Lua.
    pub const OUT_OF_MEMORY: &'static str = "not enough memory";

    /// Returns true if this is a Rust error caused by not having enough memory.
    pub fn is_out_of_memory(&self) -> bool {
        matches!(self, Error::Runtime(err) if err.is_out_of_memory())
    }

    /// Turn a Lua [`Value`] into an `Error`.
    ///
    /// If the provided value is a [`UserData`] object which holds a [`RuntimeError`], then this
    /// conversion will clone the held `RuntimeError` and properly return an [`Error::Runtime`]
    /// variant. This is how Rust errors are properly transported through Lua: a `RuntimeError`
    /// which is turned into a `Value` with [`Error::to_value`] will always turn back into a
    /// `RuntimeError` error with [`Error::from_value`].
    ///
    /// If the given value is *any other* kind of Lua value, then this will return a [`LuaError`]
    /// instead.
    pub fn from_value(value: Value<'gc>) -> Self {
        if let Value::UserData(ud) = value {
            if let Ok(err) = ud.downcast_static::<RuntimeError>() {
                return Error::Runtime(err.clone());
            }
        }

        Error::Lua(value.into())
    }

    /// Convert an `Error` into a Lua value.
    ///
    /// For Lua errors, this simply returns the original Lua [`Value`] directly.
    ///
    /// For Rust errors, this will return a [`UserData`] value which holds a [`RuntimeError`]. The
    /// `UserData` object will also have a `__tostring` metamethod which prints the error properly
    /// when printed from Lua.
    ///
    /// The exception are errors caused by not having enough memory, which are always the string
    /// [`Error::OUT_OF_MEMORY`]. This matches PUC-Rio Lua, and doesn't require any memory.
    pub fn to_value(&self, ctx: Context<'gc>) -> Value<'gc> {
        match self {
            Error::Lua(err) => err.0,
            Error::Runtime(err) if err.is_out_of_memory() => {
                Value::String(ctx.intern_static(Self::OUT_OF_MEMORY.as_bytes()))
            }
            Error::Runtime(err) => {
                #[derive(Copy, Clone, Collect)]
                #[collect(no_drop)]
                struct UDMeta<'gc>(Table<'gc>);

                impl<'gc> Singleton<'gc> for UDMeta<'gc> {
                    fn create(ctx: Context<'gc>) -> Self {
                        let table = Table::new(&ctx);
                        table
                            .set(
                                ctx,
                                MetaMethod::ToString,
                                Callback::from_fn(&ctx, |ctx, _, mut stack| {
                                    let ud = stack.consume::<UserData>(ctx)?;
                                    let error = ud.downcast_static::<RuntimeError>()?;
                                    stack.replace(ctx, error.to_string());
                                    Ok(CallbackReturn::Return)
                                }),
                            )
                            .unwrap();
                        Self(table)
                    }
                }

                let ud = UserData::new_static(&ctx, err.clone());
                ud.set_metatable(&ctx, Some(ctx.singleton::<Rootable![UDMeta<'_>]>().0));
                ud.into()
            }
        }
    }

    pub fn to_extern(&self) -> ExternError {
        self.clone().into_extern()
    }

    pub fn into_extern(self) -> ExternError {
        self.into()
    }
}

impl<'gc> IntoValue<'gc> for Error<'gc> {
    fn into_value(self, ctx: Context<'gc>) -> Value<'gc> {
        self.to_value(ctx)
    }
}

impl<'gc> FromValue<'gc> for Error<'gc> {
    fn from_value(_: Context<'gc>, value: Value<'gc>) -> Result<Self, TypeError> {
        Ok(Error::from_value(value))
    }
}

/// An [`enum@Error`] that is not bound to the GC context.
#[derive(Debug, Clone)]
pub enum ExternError {
    Lua(ExternLuaError),
    Runtime(RuntimeError),
}

impl fmt::Display for ExternError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExternError::Lua(err) => write!(f, "lua error: {err}"),
            ExternError::Runtime(err) => write!(f, "runtime error: {err:#}"),
        }
    }
}

impl StdError for ExternError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            ExternError::Lua(err) => Some(err),
            ExternError::Runtime(err) => Some(err.as_ref()),
        }
    }
}

impl ExternError {
    pub fn root_cause(&self) -> &(dyn StdError + 'static) {
        match self {
            ExternError::Lua(err) => err,
            ExternError::Runtime(err) => err.root_cause(),
        }
    }
}

impl From<ExternLuaError> for ExternError {
    fn from(error: ExternLuaError) -> Self {
        Self::Lua(error)
    }
}

impl From<RuntimeError> for ExternError {
    fn from(error: RuntimeError) -> Self {
        Self::Runtime(error)
    }
}

impl<'gc> From<Error<'gc>> for ExternError {
    fn from(err: Error<'gc>) -> Self {
        match err {
            Error::Lua(err) => err.to_extern().into(),
            Error::Runtime(e) => e.into(),
        }
    }
}
