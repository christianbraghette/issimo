use core::{cell::Cell, pin::Pin};

use issimo_gc::Collect;

use crate::{
    error::ErrorMessage,
    lua::Iterators,
    meta_ops::{self, MetaResult},
    table::NextValue,
    thread::string_error,
    BoxSequence, Callback, CallbackReturn, Context, Error, Execution, FromValue, Function, Integer,
    IntoValue, MessageHandler, MetaMethod, Number, Sequence, SequencePoll, Stack, String, Table,
    TypeError, Value, Variadic,
};

pub fn load_base<'gc>(ctx: Context<'gc>) {
    ctx.set_global(
        "tonumber",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            use crate::string_utils::{read_neg, trim_whitespace};

            fn extract_number_data(bytes: &[u8]) -> (&[u8], bool) {
                let bytes = trim_whitespace(bytes);
                let (is_neg, bytes) = read_neg(bytes);
                (bytes, is_neg)
            }

            if stack.is_empty() {
                return Err(TypeError::invalid_argument(1, "value expected").into());
            } else if stack.len() == 1 || stack.get(1).is_nil() {
                let prenumber = stack.consume::<Value>(ctx)?;
                stack.replace(ctx, prenumber.to_numeric().unwrap_or(Value::Nil));
            } else {
                let (value, base) = stack.consume::<(Value, Integer)>(ctx)?;
                // Avoid implicitly converting value to a string
                let s = match value {
                    Value::String(s) => s,
                    _ => {
                        return Err(TypeError::new("string", value.type_name())
                            .with_argument(1)
                            .into())
                    }
                };
                if !(2..=36).contains(&base) {
                    return Err(TypeError::invalid_argument(2, "base out of range").into());
                }
                let (bytes, is_neg) = extract_number_data(s.as_bytes());
                let result = (!bytes.is_empty()).then_some(bytes).and_then(|bytes| {
                    bytes
                        .iter()
                        .map(|b| {
                            if b.is_ascii_digit() {
                                Some((*b - b'0') as Integer)
                            } else if b.is_ascii_lowercase() {
                                Some((*b - b'a') as Integer + 10)
                            } else if b.is_ascii_uppercase() {
                                Some((*b - b'A') as Integer + 10)
                            } else {
                                None
                            }
                        })
                        .try_fold(0 as Integer, |acc, v| match v {
                            Some(v) if v < base => Some(acc.wrapping_mul(base).wrapping_add(v)),
                            _ => None,
                        })
                        .map(|v| if is_neg { v.wrapping_neg() } else { v })
                });
                stack.replace(ctx, result.map(Value::Integer).unwrap_or(Value::Nil));
            }

            Ok(CallbackReturn::Return)
        }),
    );

    ctx.set_global(
        "tostring",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            if stack.is_empty() {
                Err(TypeError::invalid_argument(1, "value expected").into())
            } else {
                match meta_ops::tostring(ctx, stack.get(0))? {
                    MetaResult::Value(v) => {
                        stack[0] = v;
                        stack.drain(1..);
                        Ok(CallbackReturn::Return)
                    }
                    MetaResult::Call(call) => {
                        stack.replace(ctx, Variadic(call.args));
                        Ok(CallbackReturn::Call {
                            function: call.function,
                            then: Some(BoxSequence::new(&ctx, CheckString)),
                        })
                    }
                }
            }
        }),
    );

    ctx.set_global(
        "error",
        Callback::from_fn(&ctx, |ctx, exec, mut stack| {
            let (error, level): (Value, Option<Integer>) = stack.consume(ctx)?;
            let level = usize::try_from(level.unwrap_or(1)).unwrap_or(0);
            Err(exec.error_with_position(ctx, error, level))
        }),
    );

    ctx.set_global(
        "assert",
        Callback::from_fn(&ctx, |_, _, stack| {
            if stack.is_empty() {
                Err(TypeError::invalid_argument(1, "value expected").into())
            } else if stack.get(0).to_bool() {
                Ok(CallbackReturn::Return)
            } else if stack.len() == 1 {
                // With the position, like `luaL_error`.
                Err(ErrorMessage("assertion failed!").into())
            } else {
                Err(stack.get(1).into())
            }
        }),
    );

    ctx.set_global(
        "pcall",
        Callback::from_fn(&ctx, move |ctx, _, mut stack| {
            if stack.is_empty() {
                return Err(TypeError::invalid_argument(1, "value expected").into());
            }
            let function = match meta_ops::call(ctx, stack.get(0)) {
                Ok(function) => function,
                Err(err) => {
                    let err = string_error(ctx, format_args!("{err}"));
                    stack.replace(ctx, (false, err));
                    return Ok(CallbackReturn::Return);
                }
            };
            stack.pop_front();
            Ok(CallbackReturn::Call {
                function,
                then: Some(BoxSequence::new(&ctx, PCall)),
            })
        }),
    );

    ctx.set_global(
        "xpcall",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let function = stack.get(0);
            let handler =
                Function::from_value(ctx, stack.get(1)).map_err(|err| err.with_argument(2))?;
            stack.drain(..2);
            match meta_ops::call(ctx, function) {
                Ok(function) => Ok(CallbackReturn::Call {
                    function,
                    then: Some(BoxSequence::new(
                        &ctx,
                        XPCall {
                            handler,
                            is_handling: false,
                        },
                    )),
                }),
                Err(err) => {
                    stack.replace(ctx, string_error(ctx, format_args!("{err}")));
                    Ok(CallbackReturn::Call {
                        function: handler,
                        then: Some(BoxSequence::new(
                            &ctx,
                            XPCall {
                                handler,
                                is_handling: true,
                            },
                        )),
                    })
                }
            }
        }),
    );

    ctx.set_global(
        "type",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            if stack.is_empty() {
                Err(TypeError::invalid_argument(1, "value expected").into())
            } else {
                stack.replace(ctx, stack.get(0).type_name());
                Ok(CallbackReturn::Return)
            }
        }),
    );

    ctx.set_global(
        "select",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let ind = stack.get(0);
            if let Some(n) = ind.to_integer() {
                if n >= 1 {
                    let last = (n as usize).min(stack.len());
                    stack.drain(0..last);
                    return Ok(CallbackReturn::Return);
                } else if n < 0 {
                    let inverse_index = n.unsigned_abs() as usize;
                    let len = stack.len();
                    if inverse_index < len {
                        stack.drain(0..len - inverse_index);
                        return Ok(CallbackReturn::Return);
                    }
                }
            }

            if matches!(ind, Value::String(s) if s == b"#") {
                stack.replace(ctx, stack.len() as Integer - 1);
                return Ok(CallbackReturn::Return);
            }

            Err(if ind.to_number().is_some() {
                TypeError::invalid_argument(1, "index out of range")
            } else {
                TypeError::new("number", ind.type_name()).with_argument(1)
            }
            .into())
        }),
    );

    ctx.set_global(
        "rawget",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let (table, key): (Table, Value) = stack.consume(ctx)?;
            stack.replace(ctx, table.get_value(ctx, key));
            Ok(CallbackReturn::Return)
        }),
    );

    ctx.set_global(
        "rawequal",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            if stack.len() < 2 {
                let argument = stack.len() as u8 + 1;
                return Err(TypeError::invalid_argument(argument, "value expected").into());
            }
            let (a, b): (Value, Value) = stack.consume(ctx)?;
            stack.replace(ctx, meta_ops::raw_equal(a, b));
            Ok(CallbackReturn::Return)
        }),
    );

    ctx.set_global(
        "rawlen",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let length = match stack.get(0) {
                Value::Table(table) => table.length(),
                Value::String(string) => string.len(),
                _ => return Err(TypeError::invalid_argument(1, "table or string expected").into()),
            };
            stack.replace(ctx, length);
            Ok(CallbackReturn::Return)
        }),
    );

    ctx.set_global(
        "rawset",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let (table, key, value): (Table, Value, Value) = stack.consume(ctx)?;
            table.set(ctx, key, value)?;
            stack.replace(ctx, table);
            Ok(CallbackReturn::Return)
        }),
    );

    ctx.set_global(
        "getmetatable",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            if stack.is_empty() {
                return Err(TypeError::invalid_argument(1, "value expected").into());
            }
            let metatable = meta_ops::metatable(ctx, stack.get(0));
            // This field hides the metatable.
            let value = match metatable.map(|mt| mt.get_value(ctx, "__metatable")) {
                Some(value) if !value.is_nil() => value,
                _ => metatable.into_value(ctx),
            };
            stack.replace(ctx, value);
            Ok(CallbackReturn::Return)
        }),
    );

    ctx.set_global(
        "setmetatable",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let table = match stack.get(0) {
                Value::Table(table) => table,
                _ if stack.is_empty() => {
                    return Err(TypeError::new("table", "no value").with_argument(1).into())
                }
                value => {
                    return Err(TypeError::new("table", value.type_name())
                        .with_argument(1)
                        .into())
                }
            };
            let metatable = match stack.get(1) {
                Value::Table(metatable) => Some(metatable),
                Value::Nil if stack.len() > 1 => None,
                value => {
                    let found = if stack.len() > 1 {
                        value.type_name()
                    } else {
                        "no value"
                    };
                    return Err(TypeError::new("nil or table", found)
                        .with_argument(2)
                        .into());
                }
            };
            if table
                .metatable()
                .is_some_and(|mt| !mt.get_value(ctx, "__metatable").is_nil())
            {
                return Err(ErrorMessage("cannot change a protected metatable").into());
            }
            if table.set_metatable_with_fields(ctx, metatable).is_err() {
                return Ok(CallbackReturn::Retry);
            }
            stack.replace(ctx, table);
            Ok(CallbackReturn::Return)
        }),
    );

    fn next<'gc>(
        table: Table<'gc>,
        index: Value<'gc>,
    ) -> Result<(Value<'gc>, Value<'gc>), ErrorMessage> {
        match table.next(index) {
            NextValue::Found { key, value } => Ok((key, value)),
            NextValue::Last => Ok((Value::Nil, Value::Nil)),
            NextValue::NotFound => Err(ErrorMessage("invalid key to 'next'")),
        }
    }

    let next = Callback::from_fn(&ctx, |ctx, _, mut stack| {
        let (table, index): (Table, Value) = stack.consume(ctx)?;
        match next(table, index)? {
            (Value::Nil, _) => stack.replace(ctx, Value::Nil),
            entry => stack.replace(ctx, entry),
        }
        Ok(CallbackReturn::Return)
    });

    ctx.set_global("next", next);

    ctx.set_global(
        "pairs",
        Callback::from_fn_with(&ctx, next, move |next, ctx, _, mut stack| {
            if stack.is_empty() {
                return Err(TypeError::new("table", "no value").with_argument(1).into());
            }
            let table = stack.get(0);
            if let Some(mt) = meta_ops::metatable(ctx, table) {
                /// Simply matches PUC-Rio behavior of returning the first 3 elements of the __pairs metacall
                #[derive(Collect)]
                #[collect(require_static)]
                struct PairsReturn;

                impl<'gc> Sequence<'gc> for PairsReturn {
                    fn message_handler(self: Pin<&mut Self>) -> crate::MessageHandler<'gc> {
                        crate::MessageHandler::Propagate
                    }

                    fn poll(
                        self: Pin<&mut Self>,
                        _ctx: Context<'gc>,
                        _exec: Execution<'gc, '_>,
                        mut stack: Stack<'gc, '_>,
                    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
                        stack.resize(3);
                        Ok(SequencePoll::Return)
                    }
                }

                let pairs = mt.get_value(ctx, MetaMethod::Pairs);
                if !pairs.is_nil() {
                    let function = meta_ops::call(ctx, pairs)?;
                    stack.replace(ctx, table);
                    return Ok(CallbackReturn::Call {
                        function,
                        then: Some(BoxSequence::new(&ctx, PairsReturn)),
                    });
                }
            }

            if !matches!(table, Value::Table(_)) {
                return Err(TypeError::new("table", table.type_name())
                    .with_argument(1)
                    .into());
            }
            stack.replace(ctx, (*next, table, Value::Nil));
            Ok(CallbackReturn::Return)
        }),
    );

    let inext = Callback::from_fn(&ctx, |ctx, _, mut stack| {
        let (table, index): (Value, Option<Integer>) = stack.consume(ctx)?;
        let next_index = index.unwrap_or(0).wrapping_add(1);
        Ok(match meta_ops::index(ctx, table, next_index.into())? {
            MetaResult::Value(v) => {
                if !v.is_nil() {
                    stack.extend([next_index.into(), v]);
                }
                CallbackReturn::Return
            }
            MetaResult::Call(call) => {
                #[derive(Collect)]
                #[collect(require_static)]
                struct INext(Integer);

                impl<'gc> Sequence<'gc> for INext {
                    fn message_handler(self: Pin<&mut Self>) -> crate::MessageHandler<'gc> {
                        crate::MessageHandler::Propagate
                    }

                    fn poll(
                        self: Pin<&mut Self>,
                        _ctx: Context<'gc>,
                        _exec: Execution<'gc, '_>,
                        mut stack: Stack<'gc, '_>,
                    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
                        if !stack.get(0).is_nil() {
                            stack.push_front(self.0.into());
                        }
                        Ok(SequencePoll::Return)
                    }
                }

                stack.extend(call.args);
                CallbackReturn::Call {
                    function: call.function,
                    then: Some(BoxSequence::new(&ctx, INext(next_index))),
                }
            }
        })
    });

    ctx.set_iterators(Iterators {
        next: Some(next),
        ipairs: Some(inext),
    });

    ctx.set_global(
        "ipairs",
        Callback::from_fn_with(&ctx, inext, move |inext, ctx, _, mut stack| {
            if stack.is_empty() {
                return Err(TypeError::new("table", "no value").with_argument(1).into());
            }
            let table = stack.get(0);
            stack.replace(ctx, (*inext, table, 0));
            Ok(CallbackReturn::Return)
        }),
    );

    load_collectgarbage(ctx);

    #[cfg(feature = "compiler")]
    ctx.set_global("load", Callback::from_fn(&ctx, super::load::load));

    ctx.set_global("_G", ctx.globals());
    ctx.set_global("_VERSION", "Lua 5.4");
}

pub(crate) fn load_collectgarbage<'gc>(ctx: Context<'gc>) {
    // This has no other effect than returning it again.
    let is_generational = Cell::new(false);
    ctx.set_global(
        "collectgarbage",
        Callback::from_fn(&ctx, move |ctx, mut exec, mut stack| {
            let option = stack.consume::<Option<String>>(ctx)?;
            match option.map_or(&b"collect"[..], |s| s.as_bytes()) {
                b"count" => {
                    stack.replace(ctx, ctx.memory_in_use() as Number / 1024.0);
                }
                option @ (b"collect" | b"step") => {
                    // This is only possible outside of the arena. It is done after returning from this
                    // callback, and before executing anything else.
                    ctx.metrics().out_of_memory();
                    exec.fuel().interrupt();
                    if option == b"step" {
                        stack.replace(ctx, true);
                    } else {
                        stack.replace(ctx, 0);
                    }
                }
                b"isrunning" => stack.replace(ctx, true),
                // Only the firmware can change how garbage is collected, so these have no effect.
                b"stop" | b"restart" | b"setpause" | b"setstepmul" => stack.replace(ctx, 0),
                option @ (b"incremental" | b"generational") => {
                    let previous = is_generational.replace(option == b"generational");
                    stack.replace(
                        ctx,
                        if previous {
                            "generational"
                        } else {
                            "incremental"
                        },
                    );
                }
                _ => return Err(TypeError::invalid_argument(1, "invalid option").into()),
            }
            Ok(CallbackReturn::Return)
        }),
    );
}

/// Makes sure that a `__tostring` metamethod has returned a string.
#[derive(Collect)]
#[collect(require_static)]
struct CheckString;

impl<'gc> Sequence<'gc> for CheckString {
    fn message_handler(self: Pin<&mut Self>) -> crate::MessageHandler<'gc> {
        crate::MessageHandler::Propagate
    }

    fn poll(
        self: Pin<&mut Self>,
        _ctx: Context<'gc>,
        _exec: Execution<'gc, '_>,
        mut stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        if !stack.get(0).is_implicit_string() {
            return Err(ErrorMessage("'__tostring' must return a string").into());
        }
        stack.resize(1);
        Ok(SequencePoll::Return)
    }
}

/// The frame below the function that is called by `xpcall`.
///
/// The message handler is called by the executor on top of the frame that has raised the error, before
/// it is unwound. When the function can't be called at all, this sequence calls the handler itself.
#[derive(Collect)]
#[collect(no_drop)]
struct XPCall<'gc> {
    handler: Function<'gc>,
    is_handling: bool,
}

impl<'gc> Sequence<'gc> for XPCall<'gc> {
    fn poll(
        self: Pin<&mut Self>,
        ctx: Context<'gc>,
        _exec: Execution<'gc, '_>,
        mut stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        stack.into_front(ctx, !self.is_handling);
        Ok(SequencePoll::Return)
    }

    fn error(
        self: Pin<&mut Self>,
        ctx: Context<'gc>,
        _exec: Execution<'gc, '_>,
        error: Error<'gc>,
        mut stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        // This is the result of the handler, or an error of the handler itself.
        stack.replace(ctx, (false, error));
        Ok(SequencePoll::Return)
    }

    fn message_handler(self: Pin<&mut Self>) -> MessageHandler<'gc> {
        if self.is_handling {
            MessageHandler::None
        } else {
            MessageHandler::Call(self.handler)
        }
    }
}

#[derive(Collect)]
#[collect(require_static)]
pub struct PCall;

impl<'gc> Sequence<'gc> for PCall {
    fn poll(
        self: Pin<&mut Self>,
        ctx: Context<'gc>,
        _exec: Execution<'gc, '_>,
        mut stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        stack.into_front(ctx, true);
        Ok(SequencePoll::Return)
    }

    fn error(
        self: Pin<&mut Self>,
        ctx: Context<'gc>,
        _exec: Execution<'gc, '_>,
        error: Error<'gc>,
        mut stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        stack.replace(ctx, (false, error));
        Ok(SequencePoll::Return)
    }
}
