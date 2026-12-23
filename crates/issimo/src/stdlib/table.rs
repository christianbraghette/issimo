use core::pin::Pin;

use issimo_gc::{metrics::MemoryError, Collect, Mutation};

use crate::{
    async_callback::{AsyncSequence, Locals},
    async_sequence,
    bytecode::Bytecode,
    error::ErrorMessage,
    fuel::count_fuel,
    meta_ops::{self, concat_separated, ConcatMetaResult, MetaOperatorError, MetaResult},
    table::RawTable,
    thread::string_error,
    BoxSequence, Callback, CallbackReturn, Closure, Context, Error, Execution, Function, Integer,
    IntoValue, MetaMethod, Sequence, SequencePoll, SequenceReturn, Stack, StashedError,
    StashedFunction, StashedTable, StashedValue, Table, TypeError, Value,
};

pub fn load_table<'gc>(ctx: Context<'gc>) {
    let table = Table::new(&ctx);

    table.set_field(
        ctx,
        "pack",
        Callback::from_fn(&ctx, |ctx, _, stack| {
            Ok(CallbackReturn::Sequence(BoxSequence::new(
                &ctx,
                Pack::SetLength {
                    table: Table::new(&ctx).into(),
                    length: stack.len(),
                },
            )))
        }),
    );

    let unpack: Function<'gc> = Callback::from_fn(&ctx, |ctx, _, mut stack| {
        let (table, start_arg, end_arg): (Value<'gc>, Option<Integer>, Option<Integer>) =
            stack.consume(ctx)?;

        let start = start_arg.unwrap_or(1);
        let seq = if let Some(end) = end_arg {
            if start > end {
                return Ok(CallbackReturn::Return);
            }

            let length = try_compute_length(start, end)
                .ok_or_else(|| ErrorMessage("too many results to unpack"))?;
            Unpack::MainLoop {
                start,
                table,
                length,
                index: 0,
                batch_end: 0,
                callback_return: false,
            }
        } else {
            Unpack::FindLength { start, table }
        };

        Ok(CallbackReturn::Sequence(BoxSequence::new(&ctx, seq)))
    })
    .into();

    table.set_field(ctx, "unpack", unpack.clone());

    table.set_field(
        ctx,
        "concat",
        Callback::from_fn_with(&ctx, unpack, move |unpack, ctx, _exec, mut stack| {
            let sep = stack.remove(1).unwrap_or_default();
            // Like `checktab` of PUC-Rio Lua.
            let list = stack.get(0);
            let can_index = |m: Table<'gc>| {
                !m.get_raw(MetaMethod::Index.name().into_value(ctx)).is_nil()
                    && !m.get_raw(MetaMethod::Len.name().into_value(ctx)).is_nil()
            };
            if !matches!(list, Value::Table(_))
                && !meta_ops::metatable(ctx, list).is_some_and(can_index)
            {
                return Err(TypeError::new("table", list.type_name())
                    .with_argument(1)
                    .into());
            }
            let start = match stack.get(1) {
                Value::Nil => 1,
                value => value.to_integer().unwrap_or(1),
            };

            let then_impl = Callback::from_fn_with(&ctx, sep, move |sep, ctx, exec, mut stack| {
                let values = &stack[..];
                // Values that are not strings or numbers need a `__concat` metamethod.
                let has_concat = |value: Value<'gc>| {
                    meta_ops::metatable(ctx, value).is_some_and(|m| {
                        !m.get_raw(MetaMethod::Concat.name().into_value(ctx))
                            .is_nil()
                    })
                };
                if let Some(i) = values
                    .iter()
                    .position(|&v| !v.is_implicit_string() && !has_concat(v))
                {
                    let index = start.wrapping_add(i as Integer);
                    let message = string_error(
                        ctx,
                        format_args!("invalid value (at index {index}) in table for 'concat'"),
                    );
                    return Err(exec.error_with_position(ctx, message.to_value(ctx), 1));
                }
                let result = match concat_separated(ctx, values, *sep) {
                    Err(MetaOperatorError::OutOfMemory(_)) => return Ok(CallbackReturn::Retry),
                    result => result?,
                };
                match result {
                    ConcatMetaResult::Value(v) => {
                        stack.replace(ctx, v);
                        Ok(CallbackReturn::Return)
                    }
                    ConcatMetaResult::Call(func) => Ok(CallbackReturn::Call {
                        function: func,
                        then: None,
                    }),
                }
            });

            #[derive(Collect)]
            #[collect(no_drop)]
            struct CallSequence<'gc>(Function<'gc>);

            impl<'gc> Sequence<'gc> for CallSequence<'gc> {
                fn message_handler(self: Pin<&mut Self>) -> crate::MessageHandler<'gc> {
                    crate::MessageHandler::Propagate
                }

                fn poll(
                    self: Pin<&mut Self>,
                    _ctx: Context<'gc>,
                    _exec: Execution<'gc, '_>,
                    _stack: Stack<'gc, '_>,
                ) -> Result<SequencePoll<'gc>, Error<'gc>> {
                    Ok(SequencePoll::TailCall(self.0))
                }
            }

            // Defer to table.unpack for indexing implementation.
            Ok(CallbackReturn::Call {
                function: *unpack,
                then: Some(BoxSequence::new(&ctx, CallSequence(then_impl.into()))),
            })
        }),
    );

    table.set_field(ctx, "remove", Callback::from_fn(&ctx, table_remove_impl));

    table.set_field(ctx, "insert", Callback::from_fn(&ctx, table_insert_impl));

    // These are created with `issimo-luac` (there is a test that checks it), so that the compiler is not
    // needed to load them. They have their own environment, so that they work like functions in C: changing
    // a global variable does not affect them, and the base library does not have to be loaded.
    let env = lua_environment(ctx);
    let sort = crate::include_bytecode!("table/sort.luac");
    let func = Closure::from_bytecode(ctx, || Bytecode::verify(sort), env).unwrap();
    table.set_field(ctx, "sort", func);

    let move_ = crate::include_bytecode!("table/move.luac");
    let func = Closure::from_bytecode(ctx, || Bytecode::verify(move_), env).unwrap();
    table.set_field(ctx, "move", func);

    ctx.set_global("table", table);
}

/// The functions that `sort.lua` and `move.lua` use.
fn lua_environment<'gc>(ctx: Context<'gc>) -> Table<'gc> {
    let env = Table::new(&ctx);
    env.set_field(
        ctx,
        "error",
        Callback::from_fn(&ctx, |ctx, exec, mut stack| {
            let (error, level): (Value, Integer) = stack.consume(ctx)?;
            Err(exec.error_with_position(ctx, error, level as usize))
        }),
    );
    env.set_field(
        ctx,
        "type",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            stack.replace(ctx, stack.get(0).type_name());
            Ok(CallbackReturn::Return)
        }),
    );
    env.set_field(
        ctx,
        "tonumber",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            stack.replace(ctx, stack.get(0).to_numeric().unwrap_or(Value::Nil));
            Ok(CallbackReturn::Return)
        }),
    );
    // Like `checktab` of PUC-Rio Lua: other values can be used if they have the metamethods of a table.
    env.set_field(
        ctx,
        "is_table",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let metatable = match stack.get(0) {
                Value::Table(_) => {
                    stack.replace(ctx, true);
                    return Ok(CallbackReturn::Return);
                }
                Value::UserData(u) => u.metatable(),
                _ => None,
            };
            let has = |method: MetaMethod| {
                metatable.is_some_and(|m| !m.get_raw(method.name().into_value(ctx)).is_nil())
            };
            let is_table =
                has(MetaMethod::Index) && has(MetaMethod::NewIndex) && has(MetaMethod::Len);
            stack.replace(ctx, is_table);
            Ok(CallbackReturn::Return)
        }),
    );
    env
}

fn prep_metaop_call<'gc, const N: usize>(
    ctx: Context<'gc>,
    mut stack: Stack<'gc, '_>,
    locals: Locals<'gc, '_>,
    res: MetaResult<'gc, N>,
) -> Option<StashedFunction> {
    match res {
        MetaResult::Value(v) => {
            stack.push_back(v);
            None
        }
        MetaResult::Call(call) => {
            stack.extend(call.args);
            Some(locals.stash(&ctx, call.function))
        }
    }
}

async fn index_helper(
    seq: &mut AsyncSequence,
    table: &StashedTable,
    key: Integer,
    bottom: usize,
) -> Result<(), StashedError> {
    let call = seq.try_enter(|ctx, locals, _, stack| {
        let table = locals.fetch(table);
        let call = meta_ops::index(ctx, Value::Table(table), Value::Integer(key))?;
        Ok(prep_metaop_call(ctx, stack, locals, call))
    })?;
    if let Some(call) = call {
        seq.call(&call, bottom).await?;
        seq.enter(|_, _, _, mut stack| {
            stack.resize(bottom + 1); // Truncate stack
        });
    }
    Ok(())
}

async fn index_set_helper(
    seq: &mut AsyncSequence,
    table: &StashedTable,
    key: Integer,
    value: StashedValue,
    bottom: usize,
) -> Result<(), StashedError> {
    let call = seq.try_enter(|ctx, locals, _, mut stack| {
        let table = locals.fetch(table);
        let value = locals.fetch(&value);
        let call = meta_ops::new_index(ctx, Value::Table(table), Value::Integer(key), value)?;
        match call {
            None => Ok(None),
            Some(call) => {
                stack.extend(call.args);
                Ok(Some(locals.stash(&ctx, call.function)))
            }
        }
    })?;
    if let Some(call) = call {
        seq.call(&call, bottom).await?;
        seq.enter(|_, _, _, mut stack| {
            stack.resize(bottom); // Truncate stack
        });
    }
    Ok(())
}

const FUEL_PER_SHIFTED_ITEM: i32 = 1;

fn table_remove_impl<'gc>(
    ctx: Context<'gc>,
    mut exec: Execution<'gc, '_>,
    mut stack: Stack<'gc, '_>,
) -> Result<CallbackReturn<'gc>, Error<'gc>> {
    let (table, index): (Table, Option<Integer>) = stack.consume(ctx)?;
    let length;

    let metatable = table.metatable();
    let use_fallback = metatable
        .map(|mt| {
            !mt.get_value(ctx, MetaMethod::Len).is_nil()
                || !mt.get_value(ctx, MetaMethod::Index).is_nil()
                || !mt.get_value(ctx, MetaMethod::NewIndex).is_nil()
        })
        .unwrap_or(false);

    if !use_fallback {
        // Try the fast path
        let mut inner = table.into_inner().borrow_mut(&ctx);
        match array_remove_shift(&mut inner.raw_table, index) {
            (RawArrayOpResult::Success(val), len) => {
                // Consume fuel after the operation to avoid computing length twice
                let start_idx = index.unwrap_or(len as Integer).try_into().unwrap_or(0);
                let shifted_items = len.saturating_sub(start_idx);
                exec.fuel()
                    .consume(count_fuel(FUEL_PER_SHIFTED_ITEM, shifted_items));

                stack.push_back(val);
                return Ok(CallbackReturn::Return);
            }
            (RawArrayOpResult::Possible, len) => {
                length = Some(len);
            }
            (RawArrayOpResult::Outside(key), _) => {
                let value = inner
                    .raw_table
                    .set(&ctx, Value::Integer(key), Value::Nil)
                    .unwrap_or_default();
                stack.push_back(value);
                return Ok(CallbackReturn::Return);
            }
            (RawArrayOpResult::Failed, _) => {
                return Err(TypeError::invalid_argument(2, "position out of bounds").into());
            }
        }
    } else {
        length = None;
    }

    // Fast path failed, fall back to direct indexing
    let s = async_sequence(&ctx, |locals, mut seq| {
        let table = locals.stash(&ctx, table);
        async move {
            let length = if let Some(len) = length {
                len as Integer
            } else {
                let call = seq.try_enter(|ctx, locals, _, stack| {
                    let table = locals.fetch(&table);
                    let call = meta_ops::len(ctx, Value::Table(table))?;
                    Ok(prep_metaop_call(ctx, stack, locals, call))
                })?;
                if let Some(call) = call {
                    seq.call(&call, 0).await?;
                }
                let len = seq.try_enter(|ctx, _, _, mut stack| {
                    Ok(stack
                        .consume::<Integer>(ctx)
                        .map_err(|_| ErrorMessage("object length is not an integer"))?)
                })?;
                len
            };

            let index = index.unwrap_or(length);

            // either index and length are zero, or index == length + 1 (without overflow)
            if index.saturating_sub(1) == length {
                index_helper(&mut seq, &table, index, 0).await?;
                let nil = seq.enter(|ctx, locals, _, _| locals.stash(&ctx, Value::Nil));
                index_set_helper(&mut seq, &table, index, nil, 1).await?;
                Ok(SequenceReturn::Return)
            } else if index >= 1 && index <= length {
                // Get the value of the element to remove; we'll keep it on the stack.
                index_helper(&mut seq, &table, index, 0).await?;

                // Could make this more efficient by inlining the stack manipulation;
                // only pushing the table once.
                for i in index..length {
                    // Push table[i + 1] onto stack
                    index_helper(&mut seq, &table, i + 1, 1).await?;
                    let value = seq.enter(|ctx, locals, _, mut stack| {
                        locals.stash(&ctx, stack.pop_back().unwrap_or_default())
                    });
                    // table[i] = table[i + 1]
                    index_set_helper(&mut seq, &table, i, value, 1).await?;

                    let should_continue = seq.enter(|_, _, mut exec, _| {
                        exec.fuel().consume(FUEL_PER_SHIFTED_ITEM as i32);
                        exec.fuel().should_continue()
                    });
                    if !should_continue {
                        // `__len` can return anything, so this may take a very long time.
                        seq.pending().await;
                    }
                }

                let nil = seq.enter(|ctx, locals, _, _| locals.stash(&ctx, Value::Nil));
                // table[length] = nil
                index_set_helper(&mut seq, &table, length, nil, 1).await?;

                // The last value is still on the stack
                Ok(SequenceReturn::Return)
            } else {
                seq.try_enter(|_, _, _, _| {
                    Err(TypeError::invalid_argument(2, "position out of bounds").into())
                })
            }
        }
    });
    Ok(CallbackReturn::Sequence(s))
}

fn table_insert_impl<'gc>(
    ctx: Context<'gc>,
    mut exec: Execution<'gc, '_>,
    mut stack: Stack<'gc, '_>,
) -> Result<CallbackReturn<'gc>, Error<'gc>> {
    let table: Table;
    let index: Option<Integer>;
    let value: Value;
    match stack.len() {
        0..=1 => return Err(ErrorMessage("wrong number of arguments to 'insert'").into()),
        2 => {
            (table, value) = stack.consume(ctx)?;
            index = None;
        }
        4.. => {
            return Err(ErrorMessage("wrong number of arguments to 'insert'").into());
        }
        _ => {
            let i: Integer;
            // Index must not be nil
            (table, i, value) = stack.consume(ctx)?;
            index = Some(i);
        }
    }
    let length;

    let metatable = table.metatable();
    let use_fallback = metatable
        .map(|mt| {
            !mt.get_value(ctx, MetaMethod::Len).is_nil()
                || !mt.get_value(ctx, MetaMethod::Index).is_nil()
                || !mt.get_value(ctx, MetaMethod::NewIndex).is_nil()
        })
        .unwrap_or(false);

    if !use_fallback {
        // Try the fast path
        let result = array_insert_shift(
            &ctx,
            &mut table.into_inner().borrow_mut(&ctx).raw_table,
            index,
            value,
        );
        let Ok(result) = result else {
            match index {
                Some(i) => stack.replace(ctx, (table, i, value)),
                None => stack.replace(ctx, (table, value)),
            }
            return Ok(CallbackReturn::Retry);
        };
        match result {
            (RawArrayOpResult::Success(_), len) => {
                // Consume fuel after the operation to avoid computing length twice
                let shifted_items = len.saturating_sub(
                    index
                        .unwrap_or(len.saturating_add(1) as Integer)
                        .saturating_sub(1)
                        .try_into()
                        .unwrap_or(0),
                );
                exec.fuel()
                    .consume(count_fuel(FUEL_PER_SHIFTED_ITEM, shifted_items));

                return Ok(CallbackReturn::Return);
            }
            (RawArrayOpResult::Possible, len) => {
                length = Some(len);
            }
            (RawArrayOpResult::Outside(_) | RawArrayOpResult::Failed, _) => {
                return Err(TypeError::invalid_argument(2, "position out of bounds").into());
            }
        }
    } else {
        length = None;
    }

    // Fast path failed, fall back to direct indexing
    let s = async_sequence(&ctx, |locals, mut seq| {
        let table = locals.stash(&ctx, table);
        let value = locals.stash(&ctx, value);
        async move {
            let length = if let Some(len) = length {
                len as Integer
            } else {
                let call = seq.try_enter(|ctx, locals, _, stack| {
                    let table = locals.fetch(&table);
                    let call = meta_ops::len(ctx, Value::Table(table))?;
                    Ok(prep_metaop_call(ctx, stack, locals, call))
                })?;
                if let Some(call) = call {
                    seq.call(&call, 0).await?;
                }
                let len = seq.try_enter(|ctx, _, _, mut stack| {
                    Ok(stack
                        .consume::<Integer>(ctx)
                        .map_err(|_| ErrorMessage("object length is not an integer"))?)
                })?;
                len
            };

            let end_index = match length.checked_add(1) {
                Some(i) => i,
                None => {
                    return seq.try_enter(|_, _, _, _| {
                        Err(ErrorMessage("object length is not an integer").into())
                    });
                }
            };

            let index = index.unwrap_or(end_index);

            if !(1..=end_index).contains(&index) {
                return seq.try_enter(|_, _, _, _| {
                    Err(TypeError::invalid_argument(2, "position out of bounds").into())
                });
            }

            // Avoid evaluating (index + 1), which may overflow, if the
            // index is already at or past the end.
            if index < end_index {
                // Could make this more efficient by inlining the stack manipulation;
                // only pushing the table once.
                for i in (index + 1..=end_index).rev() {
                    // Push table[i - 1] onto the stack
                    index_helper(&mut seq, &table, i - 1, 0).await?;
                    let value = seq.enter(|ctx, locals, _, mut stack| {
                        locals.stash(&ctx, stack.pop_back().unwrap_or_default())
                    });
                    // table[i] = table[i - 1]
                    index_set_helper(&mut seq, &table, i, value, 0).await?;

                    let should_continue = seq.enter(|_, _, mut exec, _| {
                        exec.fuel().consume(FUEL_PER_SHIFTED_ITEM as i32);
                        exec.fuel().should_continue()
                    });
                    if !should_continue {
                        // `__len` can return anything, so this may take a very long time.
                        seq.pending().await;
                    }
                }
            }

            // table[index] = value
            index_set_helper(&mut seq, &table, index, value, 0).await?;

            Ok(SequenceReturn::Return)
        }
    });
    Ok(CallbackReturn::Sequence(s))
}

const PACK_ELEMS_PER_FUEL: usize = 8;
const PACK_MIN_BATCH_SIZE: usize = 4096;

#[derive(Collect)]
#[collect(no_drop)]
enum Pack<'gc> {
    SetLength {
        table: Value<'gc>,
        length: usize,
    },
    MainLoop {
        table: Value<'gc>,
        length: usize,
        index: usize,
        batch_end: usize,
    },
}

impl<'gc> Sequence<'gc> for Pack<'gc> {
    fn message_handler(self: Pin<&mut Self>) -> crate::MessageHandler<'gc> {
        crate::MessageHandler::Propagate
    }

    fn poll(
        mut self: Pin<&mut Self>,
        ctx: Context<'gc>,
        mut exec: Execution<'gc, '_>,
        mut stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        if let Pack::SetLength { table, length } = *self {
            *self = Pack::MainLoop {
                table,
                length,
                index: 0,
                batch_end: 0,
            };

            if let Some(call) =
                meta_ops::new_index(ctx, table, "n".into_value(ctx), (length as Integer).into())?
            {
                stack.extend(call.args);
                return Ok(SequencePoll::Call {
                    function: call.function,
                    bottom: length,
                });
            }
        }

        let Pack::MainLoop {
            table,
            length,
            ref mut index,
            ref mut batch_end,
        } = *self
        else {
            unreachable!();
        };

        assert!(stack.len() >= length);
        // Clear out return values from any called meta_ops::new_index methods.
        stack.resize(length);

        let fuel = exec.fuel();
        while *index < length {
            if index == batch_end {
                let remaining_fuel = fuel.remaining().max(0) as usize;
                let available_elems = remaining_fuel.saturating_mul(PACK_ELEMS_PER_FUEL);

                let remaining_elems = length - *index;
                let batch_size = available_elems
                    .max(PACK_MIN_BATCH_SIZE)
                    .min(remaining_elems);

                *batch_end = *index + batch_size;

                fuel.consume((batch_size / PACK_ELEMS_PER_FUEL) as i32);
            }

            while *index < *batch_end {
                if let Some(call) =
                    meta_ops::new_index(ctx, table, (*index as Integer + 1).into(), stack[*index])?
                {
                    stack.extend(call.args);
                    return Ok(SequencePoll::Call {
                        function: call.function,
                        bottom: length,
                    });
                }
                *index += 1;
            }

            if !fuel.should_continue() {
                break;
            }
        }

        if *index < length {
            Ok(SequencePoll::Pending)
        } else {
            stack.replace(ctx, table);
            Ok(SequencePoll::Return)
        }
    }
}

/// The maximum number of values that can be unpacked, equal to the maximum stack size of PUC-Rio Lua.
/// With 32-bit integers any larger length would otherwise be a valid `usize`, and exhaust all memory.
const UNPACK_MAX_LENGTH: usize = 1_000_000;

// Try to compute the length of a range for unpack, accounting for potential overflow.
fn try_compute_length(start: Integer, end: Integer) -> Option<usize> {
    assert!(start <= end);
    end.checked_sub(start)
        .and_then(|l| l.checked_add(1))
        .and_then(|l| usize::try_from(l).ok())
        .filter(|&l| l <= UNPACK_MAX_LENGTH)
}

const UNPACK_ELEMS_PER_FUEL: usize = 8;
const UNPACK_MIN_BATCH_SIZE: usize = 4096;

#[derive(Collect)]
#[collect(no_drop)]
enum Unpack<'gc> {
    FindLength {
        start: Integer,
        table: Value<'gc>,
    },
    LengthFound {
        start: Integer,
        table: Value<'gc>,
    },
    MainLoop {
        start: Integer,
        table: Value<'gc>,
        length: usize,
        index: usize,
        batch_end: usize,
        callback_return: bool,
    },
}

impl<'gc> Sequence<'gc> for Unpack<'gc> {
    fn message_handler(self: Pin<&mut Self>) -> crate::MessageHandler<'gc> {
        crate::MessageHandler::Propagate
    }

    fn poll(
        mut self: Pin<&mut Self>,
        ctx: Context<'gc>,
        mut exec: Execution<'gc, '_>,
        mut stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        if let Unpack::FindLength { start, table } = *self {
            *self = Unpack::LengthFound { start, table };
            // We match PUC-Rio Lua here by finding the length at the *start* of the loop only. If
            // the __index metamethod or some other triggered Lua code changes the length of the
            // table, this will not be considered.
            match meta_ops::len(ctx, table)? {
                MetaResult::Value(v) => stack.push_back(v),
                MetaResult::Call(call) => {
                    stack.extend(call.args);
                    return Ok(SequencePoll::Call {
                        function: call.function,
                        bottom: 0,
                    });
                }
            }
        }

        if let Unpack::LengthFound { start, table } = *self {
            let end: Integer = stack.consume(ctx)?;
            if start > end {
                return Ok(SequencePoll::Return);
            }
            let length = try_compute_length(start, end)
                .ok_or_else(|| ErrorMessage("too many results to unpack"))?;
            *self = Unpack::MainLoop {
                start,
                table,
                length,
                index: 0,
                batch_end: 0,
                callback_return: false,
            };
        }

        let Unpack::MainLoop {
            start,
            table,
            length,
            ref mut index,
            ref mut batch_end,
            ref mut callback_return,
        } = *self
        else {
            unreachable!();
        };

        if *callback_return {
            *callback_return = false;
            // The return value for __index was pushed onto the top of the stack, precisely where
            // it's needed.
            *index += 1;
            // truncate stack to the current height
            stack.resize(*index);
        }
        debug_assert_eq!(stack.len(), *index, "index must match stack height");

        let fuel = exec.fuel();
        while *index < length {
            let batch_remaining = *batch_end - *index;
            if batch_remaining == 0 {
                let remaining_fuel = fuel.remaining().max(0) as usize;
                let available_elems = remaining_fuel.saturating_mul(UNPACK_ELEMS_PER_FUEL);

                let remaining_elems = length - *index;
                let batch_size = available_elems
                    .max(UNPACK_MIN_BATCH_SIZE)
                    .min(remaining_elems);
                if let Err(err) = stack.try_reserve(batch_size) {
                    if ctx.should_retry_allocation() {
                        fuel.interrupt();
                        return Ok(SequencePoll::Pending);
                    }
                    return Err(err.into());
                }
                *batch_end = *index + batch_size;

                fuel.consume((batch_size / UNPACK_ELEMS_PER_FUEL) as i32);
            }

            while *index < *batch_end {
                match meta_ops::index(ctx, table, (start + *index as Integer).into())? {
                    MetaResult::Value(v) => {
                        stack.push_back(v);
                    }
                    MetaResult::Call(call) => {
                        *callback_return = true;
                        stack.extend(call.args);
                        return Ok(SequencePoll::Call {
                            function: call.function,
                            bottom: *index,
                        });
                    }
                }
                *index += 1;
            }

            if *index < length && !fuel.should_continue() {
                return Ok(SequencePoll::Pending);
            }
        }

        debug_assert_eq!(*index, length, "all elements must have been accessed");
        debug_assert_eq!(length, stack.len(), "all elements must be on the stack");
        // Return values are already in-place on the stack
        Ok(SequencePoll::Return)
    }
}

#[derive(PartialEq, Debug)]
enum RawArrayOpResult<T> {
    Success(T),
    Possible,
    /// Not a part of the sequence, but allowed
    Outside(Integer),
    Failed,
}

// Try to efficiently remove a key from the array part of the table.  (`key` is one-indexed; if it
// is None, the length of the array is used instead.)
//
// If successful, returns the removed value; otherwise, indicates whether the operation is possible
// to implement with a fallback, or is impossible due to an out-of-range index.
//
// Additionally, always returns the computed length of the array from before the operation.
fn array_remove_shift<'gc>(
    table: &mut RawTable<'gc>,
    key: Option<Integer>,
) -> (RawArrayOpResult<Value<'gc>>, usize) {
    fn inner<'gc>(
        table: &mut RawTable<'gc>,
        length: usize,
        key: Option<Integer>,
    ) -> RawArrayOpResult<Value<'gc>> {
        let index;
        if let Some(k) = key {
            if k == 0 && length == 0 || k == length as Integer + 1 {
                return RawArrayOpResult::Outside(k);
            } else if k >= 1 && k <= length as Integer {
                index = (k - 1) as usize;
            } else {
                return RawArrayOpResult::Failed;
            }
        } else {
            if length == 0 {
                return RawArrayOpResult::Outside(0);
            } else {
                index = length - 1;
            }
        }

        if length > table.array_len() {
            return RawArrayOpResult::Possible;
        }
        RawArrayOpResult::Success(table.array_remove(index, length - 1))
    }

    let length = table.length() as usize;
    (inner(table, length, key), length)
}

// Try to efficiently insert a key and value into the array part of the table.  (`key` is
// one-indexed; if it is `None`, the length of the array is used instead.)
//
// The returned [`RawArrayOpResult`] indicates whether the operation was successful, or if it
// failed, whether the operation is possible to implement with a fallback, or is impossible due to
// an out-of-range index.
//
// Additionally, always returns the computed length of the array from before the operation.
fn array_insert_shift<'gc>(
    mc: &Mutation<'gc>,
    table: &mut RawTable<'gc>,
    key: Option<Integer>,
    value: Value<'gc>,
) -> Result<(RawArrayOpResult<()>, usize), MemoryError> {
    fn inner<'gc>(
        mc: &Mutation<'gc>,
        table: &mut RawTable<'gc>,
        length: usize,
        key: Option<Integer>,
        value: Value<'gc>,
    ) -> Result<RawArrayOpResult<()>, MemoryError> {
        let index;
        if let Some(k) = key {
            if k >= 1 && k <= length as Integer + 1 {
                index = (k - 1) as usize;
            } else {
                return Ok(RawArrayOpResult::Failed);
            }
        } else {
            index = length;
        }

        let array_len = table.array_len();
        if length > array_len {
            return Ok(RawArrayOpResult::Possible);
        }

        assert!(index <= length);

        if length == array_len {
            // If the array is full, grow it.
            table.grow_array(mc, 1)?;
        }

        // We know here that length < array_len(), so we shift each
        // element to the right by one. The removed one is nil.
        table.array_insert(index, length, value);
        Ok(RawArrayOpResult::Success(()))
    }

    let length = table.length() as usize;
    Ok((inner(mc, table, length, key, value)?, length))
}
