use crate::{
    Callback, CallbackReturn, Context, Error, FromValue, Integer, IntoMultiValue, MemoryError,
    MetaMethod, Stack, String, Table, Value,
};

pub fn load_string<'gc>(ctx: Context<'gc>) {
    let string = Table::new(&ctx);

    string.set_field(
        ctx,
        "len",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let string = stack.consume::<String>(ctx)?;
            let len = string.len();
            stack.replace(ctx, len);
            Ok(CallbackReturn::Return)
        }),
    );

    string.set_field(
        ctx,
        "byte",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let (string, i, j) =
                stack.consume::<(String, Option<Integer>, Option<Integer>)>(ctx)?;
            let i = i.unwrap_or(1);
            let substr = sub(string.as_bytes(), i, j.or(Some(i)))?;
            stack.try_reserve(substr.len())?;
            stack.extend(substr.iter().map(|b| Value::Integer(Integer::from(*b))));
            Ok(CallbackReturn::Return)
        }),
    );

    string.set_field(
        ctx,
        "char",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            for c in &stack {
                u8::from_value(ctx, c)?;
            }
            let Ok(string) = ctx.try_build_string(stack.len(), |buffer| {
                for (b, c) in buffer.iter_mut().zip(&stack) {
                    *b = u8::from_value(ctx, c).unwrap_or_default();
                }
            }) else {
                return Ok(CallbackReturn::Retry);
            };
            stack.replace(ctx, string);
            Ok(CallbackReturn::Return)
        }),
    );

    string.set_field(
        ctx,
        "sub",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let (string, i, j) = stack.consume::<(String, Integer, Option<Integer>)>(ctx)?;
            let substr = sub(string.as_bytes(), i, j)?;
            let substr = ctx.try_build_string(substr.len(), |b| b.copy_from_slice(substr));
            return_or_retry(ctx, stack, substr, (string, i, j))
        }),
    );

    string.set_field(
        ctx,
        "lower",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let string = stack.consume::<String>(ctx)?;
            let lowered = ctx.try_build_string(string.as_bytes().len(), |buffer| {
                buffer.copy_from_slice(&string);
                buffer.make_ascii_lowercase();
            });
            return_or_retry(ctx, stack, lowered, string)
        }),
    );

    string.set_field(
        ctx,
        "reverse",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let string = stack.consume::<String>(ctx)?;
            let reversed = ctx.try_build_string(string.as_bytes().len(), |buffer| {
                buffer.copy_from_slice(&string);
                buffer.reverse();
            });
            return_or_retry(ctx, stack, reversed, string)
        }),
    );

    string.set_field(
        ctx,
        "upper",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let string = stack.consume::<String>(ctx)?;
            let uppered = ctx.try_build_string(string.as_bytes().len(), |buffer| {
                buffer.copy_from_slice(&string);
                buffer.make_ascii_uppercase();
            });
            return_or_retry(ctx, stack, uppered, string)
        }),
    );

    super::format::load_format(ctx, string);
    super::pack::load_pack(ctx, string);
    super::search::load_search(ctx, string);

    let metatable = Table::new(&ctx);
    metatable.set_field(ctx, MetaMethod::Index.name(), string);
    ctx.set_string_metatable(Some(metatable));

    ctx.set_global("string", string);
}

/// Return a new string, or try again with the original arguments if there was not enough memory for it.
fn return_or_retry<'gc>(
    ctx: Context<'gc>,
    mut stack: Stack<'gc, '_>,
    result: Result<String<'gc>, MemoryError>,
    args: impl IntoMultiValue<'gc>,
) -> Result<CallbackReturn<'gc>, Error<'gc>> {
    match result {
        Ok(string) => {
            stack.replace(ctx, string);
            Ok(CallbackReturn::Return)
        }
        Err(_) => {
            stack.replace(ctx, args);
            Ok(CallbackReturn::Retry)
        }
    }
}

fn sub(string: &[u8], i: Integer, j: Option<Integer>) -> Result<&[u8], core::num::TryFromIntError> {
    let i = match i {
        i if i > 0 => i.saturating_sub(1).try_into()?,
        0 => 0,
        i => string.len().saturating_sub(i.unsigned_abs().try_into()?),
    };
    let j = if let Some(j) = j {
        if j >= 0 {
            j.try_into()?
        } else {
            let j: usize = j.unsigned_abs().try_into()?;
            string.len().saturating_sub(j.saturating_sub(1))
        }
    } else {
        string.len()
    }
    .clamp(0, string.len());

    Ok(if i >= j || i >= string.len() {
        &[]
    } else {
        &string[i..j]
    })
}
