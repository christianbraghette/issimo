use alloc::format;
use core::fmt::Write;

use issimo_gc::{metrics::MemoryError, Collect, Gc};
use thiserror::Error;

use crate::async_callback::{AsyncSequence, Locals};
use crate::{async_sequence, SequenceReturn, Stack};
use crate::{
    num::{integer_eq_number, IntegerDigits},
    table::{InvalidTableKey, TableError},
    value::{intern_display, ByteCounter, ByteWriter},
    Callback, CallbackReturn, Context, Function, Integer, IntoValue, String, Table, Value,
};

/// An enum of every possible Lua metamethod.
///
/// The [`MetaMethod::name`] method will return the name that Lua expects to be the key
/// for the metamethod in a metatable. For example, `MetaMethod::Add.name()` is `"__add"`,
/// `MetaMethod::Sub.name()` is `"__sub"`, etc.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Hash, Collect)]
#[collect(require_static)]
pub enum MetaMethod {
    Len,
    Index,
    NewIndex,
    Call,
    Pairs,
    Close,
    Gc,
    ToString,
    Eq,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Unm,
    IDiv,
    BAnd,
    BOr,
    BXor,
    BNot,
    Shl,
    Shr,
    Concat,
    Lt,
    Le,
}

impl MetaMethod {
    pub const fn name(self) -> &'static str {
        match self {
            MetaMethod::Len => "__len",
            MetaMethod::Index => "__index",
            MetaMethod::NewIndex => "__newindex",
            MetaMethod::Call => "__call",
            MetaMethod::Pairs => "__pairs",
            MetaMethod::Close => "__close",
            MetaMethod::Gc => "__gc",
            MetaMethod::ToString => "__tostring",
            MetaMethod::Eq => "__eq",
            MetaMethod::Add => "__add",
            MetaMethod::Sub => "__sub",
            MetaMethod::Mul => "__mul",
            MetaMethod::Div => "__div",
            MetaMethod::Mod => "__mod",
            MetaMethod::Pow => "__pow",
            MetaMethod::Unm => "__unm",
            MetaMethod::IDiv => "__idiv",
            MetaMethod::BAnd => "__band",
            MetaMethod::BOr => "__bor",
            MetaMethod::BXor => "__bxor",
            MetaMethod::BNot => "__bnot",
            MetaMethod::Shl => "__shl",
            MetaMethod::Shr => "__shr",
            MetaMethod::Concat => "__concat",
            MetaMethod::Lt => "__lt",
            MetaMethod::Le => "__le",
        }
    }

    /// What this operation does with a value, as used by error messages like "attempt to index a nil
    /// value".
    pub const fn verb(self) -> &'static str {
        match self {
            MetaMethod::Len => "get length of",
            MetaMethod::Index | MetaMethod::NewIndex => "index",
            MetaMethod::Call => "call",
            MetaMethod::Pairs => "iterate over",
            MetaMethod::Close => "close",
            MetaMethod::Gc => "finalize",
            MetaMethod::ToString => "convert to string",
            MetaMethod::Concat => "concatenate",
            MetaMethod::Eq | MetaMethod::Lt | MetaMethod::Le => "compare",
            MetaMethod::BAnd
            | MetaMethod::BOr
            | MetaMethod::BXor
            | MetaMethod::BNot
            | MetaMethod::Shl
            | MetaMethod::Shr => "perform bitwise operation on",
            MetaMethod::Add
            | MetaMethod::Sub
            | MetaMethod::Mul
            | MetaMethod::Div
            | MetaMethod::Mod
            | MetaMethod::Pow
            | MetaMethod::Unm
            | MetaMethod::IDiv => "perform arithmetic on",
        }
    }
}

impl<'gc> IntoValue<'gc> for MetaMethod {
    fn into_value(self, ctx: Context<'gc>) -> Value<'gc> {
        match self {
            MetaMethod::Index => ctx.index_names()[0].into(),
            MetaMethod::NewIndex => ctx.index_names()[1].into(),
            _ => self.name().into_value(ctx),
        }
    }
}

/// If invoking a metamethod must call Lua code, this will contain a function and arguments to call
/// to trigger it.
#[derive(Debug, Copy, Clone, Collect)]
#[collect(no_drop)]
pub struct MetaCall<'gc, const N: usize> {
    pub function: Function<'gc>,
    pub args: [Value<'gc>; N],
}

/// Return value for metamethods that return a value *or* require calling into Lua.
#[derive(Debug, Copy, Clone, Collect)]
#[collect(no_drop)]
pub enum MetaResult<'gc, const N: usize> {
    Value(Value<'gc>),
    Call(MetaCall<'gc, N>),
}

impl<'gc, const N: usize> From<Value<'gc>> for MetaResult<'gc, N> {
    fn from(value: Value<'gc>) -> Self {
        Self::Value(value)
    }
}

impl<'gc, const N: usize> From<MetaCall<'gc, N>> for MetaResult<'gc, N> {
    fn from(call: MetaCall<'gc, N>) -> Self {
        MetaResult::Call(call)
    }
}

/// The messages are the same as in PUC-Rio Lua.
#[derive(Debug, Clone, Copy, Error)]
pub enum MetaOperatorError {
    #[error("{} (metamethod '{}')", .1, &.0.name()[2..])]
    Call(MetaMethod, MetaCallError),
    /// An operand has the wrong type. The index of the operand is used to find the name of its variable,
    /// it is `None` if this is about some other value.
    #[error("attempt to {} a {} value", .0.verb(), .1)]
    Operand(MetaMethod, &'static str, Option<u8>),
    #[error("{}", if .0 == .1 {
        format!("attempt to compare two {} values", .0)
    } else {
        format!("attempt to compare {} with {}", .0, .1)
    })]
    Compare(&'static str, &'static str),
    #[error("number has no integer representation")]
    NoInteger(u8),
    #[error("attempt to divide by zero")]
    DivideByZero,
    #[error("attempt to perform 'n%0'")]
    ModuloByZero,
    #[error("{0}")]
    IndexKeyError(InvalidTableKey),
    #[error("'{}' chain too long; possible loop", .0.name())]
    ChainTooLong(MetaMethod),
    #[error("string length overflow")]
    ConcatOverflow,
    #[error("not enough memory")]
    OutOfMemory(#[source] MemoryError),
}

impl MetaOperatorError {
    /// The index of the operand that has caused this error, if there is one.
    pub fn operand(&self) -> Option<u8> {
        match *self {
            Self::Operand(_, _, operand) => operand,
            Self::NoInteger(operand) => Some(operand),
            _ => None,
        }
    }

    /// Why an operation isn't possible with two values that have no metamethod for it.
    #[cold]
    fn binary<'gc>(method: MetaMethod, lhs: Value<'gc>, rhs: Value<'gc>) -> Self {
        let (is_valid, has_integer): (fn(Value) -> bool, _) = match method {
            MetaMethod::Lt | MetaMethod::Le => {
                return Self::Compare(lhs.type_name(), rhs.type_name());
            }
            MetaMethod::Concat => (|v| v.is_implicit_string(), true),
            MetaMethod::BAnd
            | MetaMethod::BOr
            | MetaMethod::BXor
            | MetaMethod::Shl
            | MetaMethod::Shr => (|v| v.to_number().is_some(), false),
            _ => (|v| v.to_number().is_some(), true),
        };
        if !is_valid(lhs) {
            Self::Operand(method, lhs.type_name(), Some(0))
        } else if !is_valid(rhs) {
            Self::Operand(method, rhs.type_name(), Some(1))
        } else if !has_integer {
            Self::NoInteger(lhs.to_integer().is_some() as u8)
        } else if method == MetaMethod::Mod {
            Self::ModuloByZero
        } else {
            Self::DivideByZero
        }
    }
}

impl From<MemoryError> for MetaOperatorError {
    fn from(err: MemoryError) -> Self {
        Self::OutOfMemory(err)
    }
}

impl From<InvalidTableKey> for MetaOperatorError {
    fn from(err: InvalidTableKey) -> Self {
        Self::IndexKeyError(err)
    }
}

impl From<TableError> for MetaOperatorError {
    fn from(err: TableError) -> Self {
        match err {
            TableError::InvalidKey(err) => err.into(),
            TableError::OutOfMemory(err) => err.into(),
        }
    }
}

#[derive(Debug, Copy, Clone, Error)]
#[error("attempt to call a {} value", .0)]
pub struct MetaCallError(&'static str);

/// The metatable used by all operations, strings share a single one.
pub fn metatable<'gc>(ctx: Context<'gc>, val: Value<'gc>) -> Option<Table<'gc>> {
    match val {
        Value::Table(t) => t.metatable(),
        Value::UserData(u) => u.metatable(),
        Value::String(_) => ctx.string_metatable(),
        _ => None,
    }
}

fn get_metamethod<'gc>(
    ctx: Context<'gc>,
    val: Value<'gc>,
    method: MetaMethod,
) -> Option<Value<'gc>> {
    metatable(ctx, val)
        .map(|mt| mt.get_value(ctx, method))
        .filter(|v| !v.is_nil())
}

/// The function which has to be called when a variable with the attribute `<close>` goes out of scope.
pub fn close<'gc>(ctx: Context<'gc>, v: Value<'gc>) -> Result<Function<'gc>, MetaOperatorError> {
    let metamethod = get_metamethod(ctx, v, MetaMethod::Close).unwrap_or_default();
    call(ctx, metamethod).map_err(|e| MetaOperatorError::Call(MetaMethod::Close, e))
}

pub(crate) fn is_closable<'gc>(ctx: Context<'gc>, v: Value<'gc>) -> bool {
    get_metamethod(ctx, v, MetaMethod::Close).is_some()
}

/// The number of steps in a chain of `__index` or `__newindex` tables that are directly followed.
/// Longer chains return control to the `Executor`.
const MAX_DIRECT_CHAIN: usize = 16;

/// The longest chain of `__index` or `__newindex` tables, like `MAXTAGLOOP` of PUC-Rio Lua.
const MAX_CHAIN: usize = 2000;

pub fn index<'gc>(
    ctx: Context<'gc>,
    table: Value<'gc>,
    key: Value<'gc>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    index_chain(ctx, table, key, 0)
}

/// Like `index`, after following `chain` tables.
fn index_chain<'gc>(
    ctx: Context<'gc>,
    mut table: Value<'gc>,
    key: Value<'gc>,
    chain: usize,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    let mut steps = 0;
    let idx = loop {
        let idx = match table {
            Value::Table(table) => {
                let v = table.get_value(ctx, key);
                if !v.is_nil() {
                    return Ok(MetaResult::Value(v));
                }

                let idx = if let Some(mt) = table.metatable() {
                    mt.get_value(ctx, MetaMethod::Index)
                } else {
                    Value::Nil
                };

                if idx.is_nil() {
                    return Ok(MetaResult::Value(Value::Nil));
                }

                idx
            }
            _ => {
                get_metamethod(ctx, table, MetaMethod::Index).ok_or(MetaOperatorError::Operand(
                    MetaMethod::Index,
                    table.type_name(),
                    (steps == 0).then_some(0),
                ))?
            }
        };

        match idx {
            // Everything that is not a function is indexed itself, which may not be possible.
            Value::Function(_) => break idx,
            _ if chain + steps >= MAX_CHAIN => {
                return Err(MetaOperatorError::ChainTooLong(MetaMethod::Index));
            }
            _ if steps < MAX_DIRECT_CHAIN => {
                steps += 1;
                table = idx;
            }
            _ => break idx,
        }
    };

    // NOTE: The __index metamethod (and others) can easily infinite loop or enter arbitrarily long
    // chains:
    //
    // `t = {}; setmetatable(t, { __index = t }); t.a`
    //
    // PUC-Rio Lua guards the maximum length of metamethod chains to `MAXTAGLOOP` in cases where no
    // Lua code is invoked. It must do this, because otherwise Lua code could cause the interpreter
    // to infinite loop without triggering hook functions. We don't HAVE to mimic this behavior here
    // due to issimo's flexibility: the `Executor` design allows us to ensure that control is still
    // periodically returned by performing the access through a separate callback.
    //
    // We could introduce a maximum chain depth, or try to detect infinite chains in simple cases,
    // or just follow chains of metamethods in blocks to reduce the number of separate callback
    // calls. Right now, it works in the absolute *simplest* possible way.
    //
    // We could also make it a little nicer to deal with arbitrary long metamethod chains by
    // replacing the `MetaCall` machinery with a `Sequence` and allowing `Sequence` impls to
    // participate in custom backtrace printing. If done generically, every metamethod chain call
    // could print its current chain depth as part of the backtrace, helping to debug infinite
    // loops due to metamethod chains. Changing `MetaCall` to use sequences also has a potential
    // performance benefit because a `BoxSequence` can avoid allocation when the sequence is a ZST.
    Ok(MetaResult::Call(match idx {
        Value::Function(function) => MetaCall {
            function,
            args: [table, key],
        },
        table => MetaCall {
            function: Callback::from_fn_with(&ctx, chain + steps, |&chain, ctx, _, mut stack| {
                let table = stack.get(0);
                let key = stack.get(1);
                stack.clear();

                match index_chain(ctx, table, key, chain)? {
                    MetaResult::Value(v) => {
                        stack.push_back(v);
                        Ok(CallbackReturn::Return)
                    }
                    MetaResult::Call(call) => {
                        stack.extend(call.args);
                        Ok(CallbackReturn::Call {
                            function: call.function,
                            then: None,
                        })
                    }
                }
            })
            .into(),
            args: [table, key],
        },
    }))
}

pub fn new_index<'gc>(
    ctx: Context<'gc>,
    table: Value<'gc>,
    key: Value<'gc>,
    value: Value<'gc>,
) -> Result<Option<MetaCall<'gc, 3>>, MetaOperatorError> {
    new_index_chain(ctx, table, key, value, 0)
}

/// Like `new_index`, after following `chain` tables.
fn new_index_chain<'gc>(
    ctx: Context<'gc>,
    mut table: Value<'gc>,
    key: Value<'gc>,
    value: Value<'gc>,
    chain: usize,
) -> Result<Option<MetaCall<'gc, 3>>, MetaOperatorError> {
    let mut steps = 0;
    let idx = loop {
        let idx = match table {
            Value::Table(table) => {
                // If the value is present in the table, then we do not invoke the metamethod.
                if table
                    .into_inner()
                    .borrow_mut(&ctx)
                    .raw_table
                    .replace(key, value)
                    || (value.is_nil() && !table.get_raw(key).is_nil())
                {
                    if value.is_nil() {
                        table.set_raw(&ctx, key, value)?;
                    }
                    return Ok(None);
                }

                let idx = if let Some(mt) = table.metatable() {
                    mt.get_value(ctx, MetaMethod::NewIndex)
                } else {
                    Value::Nil
                };

                if idx.is_nil() {
                    // If we do not have a __newindex metamethod, then just set the table value
                    // directly.
                    table.set_raw(&ctx, key, value)?;
                    return Ok(None);
                }

                idx
            }
            _ => get_metamethod(ctx, table, MetaMethod::NewIndex).ok_or(
                MetaOperatorError::Operand(
                    MetaMethod::NewIndex,
                    table.type_name(),
                    (steps == 0).then_some(0),
                ),
            )?,
        };

        match idx {
            // Everything that is not a function is indexed itself, which may not be possible.
            Value::Function(_) => break idx,
            _ if chain + steps >= MAX_CHAIN => {
                return Err(MetaOperatorError::ChainTooLong(MetaMethod::NewIndex));
            }
            _ if steps < MAX_DIRECT_CHAIN => {
                steps += 1;
                table = idx;
            }
            _ => break idx,
        }
    };

    Ok(Some(match idx {
        Value::Function(function) => MetaCall {
            function,
            args: [table, key, value],
        },
        table => MetaCall {
            function: Callback::from_fn_with(&ctx, chain + steps, |&chain, ctx, _, mut stack| {
                let (table, key, value): (Value, Value, Value) = stack.consume(ctx)?;
                if let Some(call) = new_index_chain(ctx, table, key, value, chain)? {
                    stack.extend(call.args);
                    Ok(CallbackReturn::Call {
                        function: call.function,
                        then: None,
                    })
                } else {
                    Ok(CallbackReturn::Return)
                }
            })
            .into(),
            args: [table, key, value],
        },
    }))
}

pub fn call<'gc>(ctx: Context<'gc>, v: Value<'gc>) -> Result<Function<'gc>, MetaCallError> {
    if let Value::Function(f) = v {
        return Ok(f);
    }

    match get_metamethod(ctx, v, MetaMethod::Call).ok_or(MetaCallError(v.type_name()))? {
        f @ (Value::Function(_) | Value::Table(_) | Value::UserData(_)) => Ok(
            // NOTE: Potential for infinite or arbitrarily long chains here, see note in __index.
            //
            // Example: `t = {}; setmetatable(t, { __call = t }); t()`
            Callback::from_fn_with(&ctx, (v, f), |&(v, f), ctx, _, mut stack| {
                stack.push_front(v);
                Ok(CallbackReturn::Call {
                    function: call(ctx, f)?,
                    then: None,
                })
            })
            .into(),
        ),
        f => Err(MetaCallError(f.type_name())),
    }
}

pub fn len<'gc>(ctx: Context<'gc>, v: Value<'gc>) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    if let Value::String(s) = v {
        return Ok(MetaResult::Value(s.len().into()));
    }

    if let Some(len) = get_metamethod(ctx, v, MetaMethod::Len) {
        return Ok(MetaResult::Call(MetaCall {
            function: call(ctx, len).map_err(|e| MetaOperatorError::Call(MetaMethod::Len, e))?,
            args: [v, v],
        }));
    }

    match v {
        Value::Table(t) => Ok(MetaResult::Value(t.length().into())),
        f => Err(MetaOperatorError::Operand(
            MetaMethod::Len,
            f.type_name(),
            Some(0),
        )),
    }
}

pub fn tostring<'gc>(
    ctx: Context<'gc>,
    v: Value<'gc>,
) -> Result<MetaResult<'gc, 1>, MetaOperatorError> {
    if let Some(tostring) = get_metamethod(ctx, v, MetaMethod::ToString) {
        return Ok(MetaResult::Call(MetaCall {
            function: call(ctx, tostring)
                .map_err(|e| MetaOperatorError::Call(MetaMethod::ToString, e))?,
            args: [v],
        }));
    }

    let name = metatable(ctx, v).map(|mt| mt.get_value(ctx, "__name"));
    Ok(MetaResult::Value(match (v, name) {
        (Value::String(_), _) => v,
        (Value::Integer(_), _) => v.into_string(ctx).map_or(Value::Nil, Value::String),
        (Value::Table(t), Some(Value::String(name))) => {
            let id = Gc::id(t.into_inner());
            intern_display(ctx, format_args!("{}: {id:p}", name.display_lossy())).into()
        }
        (Value::UserData(u), Some(Value::String(name))) => {
            let id = Gc::id(u.into_inner());
            intern_display(ctx, format_args!("{}: {id:p}", name.display_lossy())).into()
        }
        _ => intern_display(ctx, v.display()).into(),
    }))
}

/// Compare two values without using any metamethod.
pub fn raw_equal<'gc>(lhs: Value<'gc>, rhs: Value<'gc>) -> bool {
    match (lhs, rhs) {
        (Value::Table(a), Value::Table(b)) => a == b,
        (Value::UserData(a), Value::UserData(b)) => a == b,
        (Value::Function(a), Value::Function(b)) => a == b,
        (Value::Thread(a), Value::Thread(b)) => a == b,
        _ => match (lhs.to_constant(), rhs.to_constant()) {
            (Some(a), Some(b)) => a.is_equal(&b),
            _ => false,
        },
    }
}

pub fn equal<'gc>(
    ctx: Context<'gc>,
    lhs: Value<'gc>,
    rhs: Value<'gc>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    Ok(match (lhs, rhs) {
        (Value::Nil, Value::Nil) => Value::Boolean(true).into(),
        (Value::Nil, _) => Value::Boolean(false).into(),

        (Value::Boolean(a), Value::Boolean(b)) => Value::Boolean(a == b).into(),
        (Value::Boolean(_), _) => Value::Boolean(false).into(),

        (Value::Integer(a), Value::Integer(b)) => Value::Boolean(a == b).into(),
        (Value::Integer(a), Value::Number(b)) => Value::Boolean(integer_eq_number(a, b)).into(),
        (Value::Integer(_), _) => Value::Boolean(false).into(),

        (Value::Number(a), Value::Number(b)) => Value::Boolean(a == b).into(),
        (Value::Number(a), Value::Integer(b)) => Value::Boolean(integer_eq_number(b, a)).into(),
        (Value::Number(_), _) => Value::Boolean(false).into(),

        (Value::String(a), Value::String(b)) => Value::Boolean(a.fast_eq(b)).into(),
        (Value::String(_), _) => Value::Boolean(false).into(),

        (Value::Function(a), Value::Function(b)) => Value::Boolean(a == b).into(),
        (Value::Function(_), _) => Value::Boolean(false).into(),

        (Value::Thread(a), Value::Thread(b)) => Value::Boolean(a == b).into(),
        (Value::Thread(_), _) => Value::Boolean(false).into(),

        (Value::Table(a), Value::Table(b)) if a == b => Value::Boolean(true).into(),
        (Value::Table(_), Value::Table(_)) => {
            if let Some(m) = get_metamethod(ctx, lhs, MetaMethod::Eq) {
                MetaResult::Call(MetaCall {
                    function: call(ctx, m)
                        .map_err(|e| MetaOperatorError::Call(MetaMethod::Eq, e))?,
                    args: [lhs, rhs],
                })
            } else if let Some(m) = get_metamethod(ctx, rhs, MetaMethod::Eq) {
                MetaResult::Call(MetaCall {
                    function: call(ctx, m)
                        .map_err(|e| MetaOperatorError::Call(MetaMethod::Eq, e))?,
                    args: [lhs, rhs],
                })
            } else {
                Value::Boolean(false).into()
            }
        }
        (Value::Table(_), _) => Value::Boolean(false).into(),

        (Value::UserData(a), Value::UserData(b)) if a == b => Value::Boolean(true).into(),
        (Value::UserData(_), Value::UserData(_)) => {
            if let Some(m) = get_metamethod(ctx, lhs, MetaMethod::Eq) {
                MetaResult::Call(MetaCall {
                    function: call(ctx, m)
                        .map_err(|e| MetaOperatorError::Call(MetaMethod::Eq, e))?,
                    args: [lhs, rhs],
                })
            } else if let Some(m) = get_metamethod(ctx, rhs, MetaMethod::Eq) {
                MetaResult::Call(MetaCall {
                    function: call(ctx, m)
                        .map_err(|e| MetaOperatorError::Call(MetaMethod::Eq, e))?,
                    args: [lhs, rhs],
                })
            } else {
                Value::Boolean(false).into()
            }
        }
        (Value::UserData(_), _) => Value::Boolean(false).into(),
    })
}

fn meta_metaop<'gc>(
    ctx: Context<'gc>,
    lhs: Value<'gc>,
    rhs: Value<'gc>,
    method: MetaMethod,
    const_op: impl Fn(Context<'gc>, Value<'gc>, Value<'gc>) -> Option<Value<'gc>>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    if let Some(value) = const_op(ctx, lhs, rhs) {
        return Ok(value.into());
    }

    let metamethod = get_metamethod(ctx, lhs, method)
        .or_else(|| get_metamethod(ctx, rhs, method))
        .ok_or_else(|| MetaOperatorError::binary(method, lhs, rhs))?;
    Ok(MetaResult::Call(MetaCall {
        function: call(ctx, metamethod).map_err(|e| MetaOperatorError::Call(method, e))?,
        args: [lhs, rhs],
    }))
}

fn meta_unary_metaop<'gc>(
    ctx: Context<'gc>,
    arg: Value<'gc>,
    method: MetaMethod,
    const_op: impl Fn(Value<'gc>) -> Option<Value<'gc>>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    if let Some(value) = const_op(arg) {
        return Ok(value.into());
    }

    let metamethod = get_metamethod(ctx, arg, method).ok_or_else(|| {
        if method == MetaMethod::BNot && arg.to_number().is_some() {
            MetaOperatorError::NoInteger(0)
        } else {
            MetaOperatorError::Operand(method, arg.type_name(), Some(0))
        }
    })?;
    Ok(MetaResult::Call(MetaCall {
        function: call(ctx, metamethod).map_err(|e| MetaOperatorError::Call(method, e))?,
        // As in PUC-Rio Lua, the second operand is the same as the first one.
        args: [arg, arg],
    }))
}

#[inline(never)]
pub fn add<'gc>(
    ctx: Context<'gc>,
    lhs: Value<'gc>,
    rhs: Value<'gc>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    meta_metaop(ctx, lhs, rhs, MetaMethod::Add, |_, a, b| {
        Some(a.to_constant()?.add(&b.to_constant()?)?.into())
    })
}

#[inline(never)]
pub fn subtract<'gc>(
    ctx: Context<'gc>,
    lhs: Value<'gc>,
    rhs: Value<'gc>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    meta_metaop(ctx, lhs, rhs, MetaMethod::Sub, |_, a, b| {
        Some(a.to_constant()?.subtract(&b.to_constant()?)?.into())
    })
}

#[inline(never)]
pub fn multiply<'gc>(
    ctx: Context<'gc>,
    lhs: Value<'gc>,
    rhs: Value<'gc>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    meta_metaop(ctx, lhs, rhs, MetaMethod::Mul, |_, a, b| {
        Some(a.to_constant()?.multiply(&b.to_constant()?)?.into())
    })
}

#[inline(never)]
pub fn float_divide<'gc>(
    ctx: Context<'gc>,
    lhs: Value<'gc>,
    rhs: Value<'gc>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    meta_metaop(ctx, lhs, rhs, MetaMethod::Div, |_, a, b| {
        Some(a.to_constant()?.float_divide(&b.to_constant()?)?.into())
    })
}

#[inline(never)]
pub fn floor_divide<'gc>(
    ctx: Context<'gc>,
    lhs: Value<'gc>,
    rhs: Value<'gc>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    meta_metaop(ctx, lhs, rhs, MetaMethod::IDiv, |_, a, b| {
        Some(a.to_constant()?.floor_divide(&b.to_constant()?)?.into())
    })
}

#[inline(never)]
pub fn modulo<'gc>(
    ctx: Context<'gc>,
    lhs: Value<'gc>,
    rhs: Value<'gc>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    meta_metaop(ctx, lhs, rhs, MetaMethod::Mod, |_, a, b| {
        Some(a.to_constant()?.modulo(&b.to_constant()?)?.into())
    })
}

#[inline(never)]
pub fn exponentiate<'gc>(
    ctx: Context<'gc>,
    lhs: Value<'gc>,
    rhs: Value<'gc>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    meta_metaop(ctx, lhs, rhs, MetaMethod::Pow, |_, a, b| {
        Some(a.to_constant()?.exponentiate(&b.to_constant()?)?.into())
    })
}

pub fn negate<'gc>(
    ctx: Context<'gc>,
    lhs: Value<'gc>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    meta_unary_metaop(ctx, lhs, MetaMethod::Unm, |val| {
        Some(val.to_constant()?.negate()?.into())
    })
}

pub fn bitwise_not<'gc>(
    ctx: Context<'gc>,
    lhs: Value<'gc>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    meta_unary_metaop(ctx, lhs, MetaMethod::BNot, |val| {
        Some(val.to_constant()?.bitwise_not()?.into())
    })
}

pub fn bitwise_and<'gc>(
    ctx: Context<'gc>,
    lhs: Value<'gc>,
    rhs: Value<'gc>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    meta_metaop(ctx, lhs, rhs, MetaMethod::BAnd, |_, a, b| {
        Some(a.to_constant()?.bitwise_and(&b.to_constant()?)?.into())
    })
}

pub fn bitwise_or<'gc>(
    ctx: Context<'gc>,
    lhs: Value<'gc>,
    rhs: Value<'gc>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    meta_metaop(ctx, lhs, rhs, MetaMethod::BOr, |_, a, b| {
        Some(a.to_constant()?.bitwise_or(&b.to_constant()?)?.into())
    })
}

pub fn bitwise_xor<'gc>(
    ctx: Context<'gc>,
    lhs: Value<'gc>,
    rhs: Value<'gc>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    meta_metaop(ctx, lhs, rhs, MetaMethod::BXor, |_, a, b| {
        Some(a.to_constant()?.bitwise_xor(&b.to_constant()?)?.into())
    })
}

pub fn shift_left<'gc>(
    ctx: Context<'gc>,
    lhs: Value<'gc>,
    rhs: Value<'gc>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    meta_metaop(ctx, lhs, rhs, MetaMethod::Shl, |_, a, b| {
        Some(a.to_constant()?.shift_left(&b.to_constant()?)?.into())
    })
}

pub fn shift_right<'gc>(
    ctx: Context<'gc>,
    lhs: Value<'gc>,
    rhs: Value<'gc>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    meta_metaop(ctx, lhs, rhs, MetaMethod::Shr, |_, a, b| {
        Some(a.to_constant()?.shift_right(&b.to_constant()?)?.into())
    })
}

#[inline(never)]
pub fn less_than<'gc>(
    ctx: Context<'gc>,
    lhs: Value<'gc>,
    rhs: Value<'gc>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    meta_metaop(ctx, lhs, rhs, MetaMethod::Lt, |_, a, b| {
        Some(a.to_constant()?.less_than(&b.to_constant()?)?.into())
    })
}

#[inline(never)]
pub fn less_equal<'gc>(
    ctx: Context<'gc>,
    lhs: Value<'gc>,
    rhs: Value<'gc>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    meta_metaop(ctx, lhs, rhs, MetaMethod::Le, |_, a, b| {
        Some(a.to_constant()?.less_equal(&b.to_constant()?)?.into())
    })
}

/// The result of a concat metaoperation, either a completed [`Value`]
/// or a [`Function`] that must be called with the values to
/// concatenate.
#[derive(Debug, Clone, Collect)]
#[collect(no_drop)]
pub enum ConcatMetaResult<'gc> {
    Value(Value<'gc>),
    Call(Function<'gc>),
}

pub fn concat<'gc>(
    ctx: Context<'gc>,
    lhs: Value<'gc>,
    rhs: Value<'gc>,
) -> Result<MetaResult<'gc, 2>, MetaOperatorError> {
    if let Some(s) = concat_strings(ctx, &[lhs, rhs], b"")? {
        return Ok(Value::String(s).into());
    }
    meta_metaop(ctx, lhs, rhs, MetaMethod::Concat, |_, _, _| None)
}

/// Concatenate a list of values directly into a new string, without allocating temporary memory.
///
/// Returns `Ok(None)` if any value is not implicitly coercible to a string.
fn concat_strings<'gc>(
    ctx: Context<'gc>,
    values: &[Value<'gc>],
    separator: &[u8],
) -> Result<Option<String<'gc>>, MetaOperatorError> {
    let mut len = values
        .len()
        .saturating_sub(1)
        .checked_mul(separator.len())
        .ok_or(MetaOperatorError::ConcatOverflow)?;
    for value in values {
        let value_len = match value {
            Value::String(s) => s.as_bytes().len(),
            &Value::Integer(i) => IntegerDigits::new(i).as_bytes().len(),
            Value::Number(_) => {
                let mut counter = ByteCounter(0);
                write!(counter, "{}", value.display())
                    .map_err(|_| MetaOperatorError::ConcatOverflow)?;
                counter.0
            }
            _ => return Ok(None),
        };
        len = len
            .checked_add(value_len)
            .ok_or(MetaOperatorError::ConcatOverflow)?;
    }
    if Integer::try_from(len).is_err() {
        return Err(MetaOperatorError::ConcatOverflow);
    }

    let string = ctx.try_build_string(len, |buffer| {
        let mut writer = ByteWriter(buffer);
        for (i, value) in values.iter().enumerate() {
            if i > 0 {
                writer.write_bytes(separator);
            }
            match value {
                Value::String(s) => writer.write_bytes(s.as_bytes()),
                &Value::Integer(i) => writer.write_bytes(IntegerDigits::new(i).as_bytes()),
                value => write!(writer, "{}", value.display()).unwrap(),
            }
        }
    })?;
    Ok(Some(string))
}

pub fn concat_many<'gc>(
    ctx: Context<'gc>,
    values: &[Value<'gc>],
) -> Result<ConcatMetaResult<'gc>, MetaOperatorError> {
    if let Some(s) = concat_strings(ctx, values, b"")? {
        return Ok(ConcatMetaResult::Value(Value::String(s)));
    }

    // Values are concatenated from right to left.
    if let Some(i) = values
        .iter()
        .rposition(|v| !v.is_implicit_string())
        .filter(|_| {
            values
                .iter()
                .all(|&v| metatable(ctx, v).is_none() || v.is_implicit_string())
        })
    {
        let i = if i > 1 || i + 1 < values.len() || values[0].is_implicit_string() {
            i
        } else {
            0
        };
        return Err(MetaOperatorError::Operand(
            MetaMethod::Concat,
            values[i].type_name(),
            u8::try_from(i).ok(),
        ));
    }

    // Fall back to a sequence-based implemenation to handle metamethods
    let func = Callback::from_fn(&ctx, |ctx, _, stack| {
        let args = stack.len();
        let s = async_sequence(&ctx, |_, mut seq| async move {
            for i in (1..args).into_iter().rev() {
                let call = seq.try_enter(|ctx, locals, _, mut stack| {
                    let bottom = i - 1;
                    let call = concat(ctx, stack[i - 1], stack[i])?;
                    let p = prepare_async_metaop(ctx, &mut stack, locals, bottom, call, 1);
                    Ok(p)
                })?;
                call.execute(&mut seq).await?;
            }
            Ok(SequenceReturn::Return)
        });
        Ok(CallbackReturn::Sequence(s))
    });
    Ok(ConcatMetaResult::Call(func.into()))
}

pub fn concat_separated<'gc>(
    ctx: Context<'gc>,
    values: &[Value<'gc>],
    separator: Value<'gc>,
) -> Result<ConcatMetaResult<'gc>, MetaOperatorError> {
    if separator.is_nil() {
        return concat_many(ctx, values);
    }

    if let Some(sep) = separator.into_string(ctx) {
        if let Some(s) = concat_strings(ctx, values, &sep)? {
            return Ok(ConcatMetaResult::Value(Value::String(s)));
        }
    }

    // Fall back to a sequence-based implemenation to handle metamethods
    let func = Callback::from_fn_with(&ctx, separator, move |&sep, ctx, _, stack| {
        let args = stack.len();
        let b = async_sequence(&ctx, |locals, mut seq| {
            let sep = locals.stash(&ctx, sep);
            async move {
                for i in (1..args).into_iter().rev() {
                    let call = seq.try_enter(|ctx, locals, _, mut stack| {
                        let bottom = i;
                        let call = concat(ctx, locals.fetch(&sep), stack[i])?;
                        let p = prepare_async_metaop(ctx, &mut stack, locals, bottom, call, 1);
                        Ok(p)
                    })?;
                    call.execute(&mut seq).await?;

                    let call = seq.try_enter(|ctx, locals, _, mut stack| {
                        let bottom = i - 1;
                        let call = concat(ctx, stack[i - 1], stack[i])?;
                        let p = prepare_async_metaop(ctx, &mut stack, locals, bottom, call, 1);
                        Ok(p)
                    })?;
                    call.execute(&mut seq).await?;
                }
                Ok(SequenceReturn::Return)
            }
        });
        Ok(CallbackReturn::Sequence(b))
    });
    Ok(ConcatMetaResult::Call(func.into()))
}

#[must_use]
struct PreparedCall {
    func: Option<crate::StashedFunction>,
    bottom: usize,
    returns: usize,
}

impl PreparedCall {
    async fn execute(self, seq: &mut AsyncSequence) -> Result<(), crate::StashedError> {
        if let Some(func) = self.func {
            seq.call(&func, self.bottom).await?;
        }
        seq.enter(|_, _, _, mut stack| {
            stack.resize(self.bottom + self.returns);
        });
        Ok(())
    }
}

fn prepare_async_metaop<'gc, const N: usize>(
    ctx: Context<'gc>,
    stack: &mut Stack<'gc, '_>,
    locals: Locals<'gc, '_>,
    bottom: usize,
    call: MetaResult<'gc, N>,
    returns: usize,
) -> PreparedCall {
    match call {
        MetaResult::Value(v) => {
            stack.resize(bottom);
            stack.push_back(v);
            PreparedCall {
                func: None,
                bottom,
                returns,
            }
        }
        MetaResult::Call(MetaCall { function, args }) => {
            stack.resize(bottom);
            stack.extend(args);
            PreparedCall {
                func: Some(locals.stash(&ctx, function)),
                bottom,
                returns,
            }
        }
    }
}
