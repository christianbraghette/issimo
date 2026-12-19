use crate::{
    error::ErrorMessage, value::ByteWriter, Callback, CallbackReturn, Context, Error, Integer,
    String, Table, TypeError, Value,
};

use super::pack::{argument, argument_index};

/// The largest value that can be encoded with up to six bytes, only `lax` functions allow more than Unicode.
const MAX_CODE: u32 = 0x7fff_ffff;
const MAX_LEN: usize = 6;
const INVALID: &str = "invalid UTF-8 code";

fn is_continuation(string: &[u8], index: usize) -> bool {
    string.get(index).is_some_and(|b| b & 0xc0 == 0x80)
}

/// Returns the code point at the start of the string, and its length in bytes.
fn decode(string: &[u8], lax: bool) -> Option<(u32, usize)> {
    let first = *string.first()?;
    if first < 0x80 {
        return Some((first.into(), 1));
    }
    let len = first.leading_ones() as usize;
    if !(2..=MAX_LEN).contains(&len) {
        return None;
    }
    let mut code = u32::from(first) & (0x7f >> len);
    for &b in string.get(1..len)? {
        if b & 0xc0 != 0x80 {
            return None;
        }
        code = code << 6 | u32::from(b & 0x3f);
    }
    // It must not be possible to use less bytes.
    let is_valid = encoded_len(code) == len && (lax || char::from_u32(code).is_some());
    is_valid.then_some((code, len))
}

fn encoded_len(code: u32) -> usize {
    match code {
        0..0x80 => 1,
        0x80..0x800 => 2,
        0x800..0x1_0000 => 3,
        0x1_0000..0x20_0000 => 4,
        0x20_0000..0x400_0000 => 5,
        _ => 6,
    }
}

fn encode(writer: &mut ByteWriter<'_>, code: u32) {
    let len = encoded_len(code);
    if len == 1 {
        return writer.write_bytes(&[code as u8]);
    }
    let mut buffer = [0; MAX_LEN];
    for (i, b) in buffer[..len].iter_mut().enumerate() {
        *b = 0x80 | (code >> (6 * (len - 1 - i)) & 0x3f) as u8;
    }
    buffer[0] |= !(0xff >> len);
    writer.write_bytes(&buffer[..len]);
}

/// Converts an index that may be relative to the end of the string. The result is not negative.
fn position(index: Integer, len: usize) -> usize {
    if index >= 0 {
        index as usize
    } else {
        (len + 1).saturating_sub(index.unsigned_abs() as usize)
    }
}

fn check(is_valid: bool, argument: u8, message: &'static str) -> Result<(), TypeError> {
    if is_valid {
        Ok(())
    } else {
        Err(TypeError::invalid_argument(argument, message))
    }
}

/// The function that is called for every iteration of `utf8.codes`.
fn next_code<'gc>(ctx: Context<'gc>, lax: bool) -> Callback<'gc> {
    Callback::from_fn(&ctx, move |ctx, _, mut stack| {
        let string: String = argument(ctx, &stack, 1)?;
        let bytes = string.as_bytes();
        // The position of the last character is also the index of the byte after its first one.
        let last = stack.get(1).to_integer().unwrap_or(0);
        let mut index = usize::try_from(last).unwrap_or(usize::MAX);
        while is_continuation(bytes, index) {
            index += 1;
        }
        stack.clear();
        if index < bytes.len() {
            match decode(&bytes[index..], lax) {
                Some((code, len)) if !is_continuation(bytes, index + len) => {
                    stack.replace(ctx, (index as Integer + 1, code as Integer));
                }
                _ => return Err(ErrorMessage(INVALID).into()),
            }
        }
        Ok(CallbackReturn::Return)
    })
}

pub fn load_utf8<'gc>(ctx: Context<'gc>) {
    let utf8 = Table::new(&ctx);

    utf8.set_field(
        ctx,
        "charpattern",
        ctx.intern_static(b"[\0-\x7f\xc2-\xfd][\x80-\xbf]*"),
    );

    utf8.set_field(
        ctx,
        "char",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let mut len = 0;
            for i in 1..=stack.len() {
                let code: Integer = argument(ctx, &stack, i)?;
                check(code >= 0, argument_index(i), "value out of range")?;
                len += encoded_len(code as u32);
            }
            let Ok(string) = ctx.try_build_string(len, |buffer| {
                let mut writer = ByteWriter(buffer);
                for code in &stack {
                    encode(
                        &mut writer,
                        code.to_integer().unwrap_or(0) as u32 & MAX_CODE,
                    );
                }
            }) else {
                return Ok(CallbackReturn::Retry);
            };
            stack.replace(ctx, string);
            Ok(CallbackReturn::Return)
        }),
    );

    utf8.set_field(
        ctx,
        "codepoint",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let string: String = argument(ctx, &stack, 1)?;
            let bytes = string.as_bytes();
            let start: Option<Integer> = argument(ctx, &stack, 2)?;
            let start = position(start.unwrap_or(1), bytes.len());
            let end: Option<Integer> = argument(ctx, &stack, 3)?;
            let end = end.map_or(start, |end| position(end, bytes.len()));
            let lax = stack.get(3).to_bool();
            check(start >= 1, 2, "out of bounds")?;
            check(end <= bytes.len(), 3, "out of bounds")?;

            let arguments = stack.len();
            let mut index = start - 1;
            while index < end {
                let Some((code, len)) = decode(&bytes[index..], lax) else {
                    return Err(ErrorMessage(INVALID).into());
                };
                if stack.try_reserve(1).is_err() {
                    stack.resize(arguments);
                    return Ok(CallbackReturn::Retry);
                }
                stack.push_back(Value::Integer(code as Integer));
                index += len;
            }
            stack.drain(..arguments);
            Ok(CallbackReturn::Return)
        }),
    );

    let next_strict = next_code(ctx, false);
    let next_lax = next_code(ctx, true);
    utf8.set_field(
        ctx,
        "codes",
        Callback::from_fn_with(
            &ctx,
            (next_strict, next_lax),
            |&(next_strict, next_lax), ctx, _, mut stack| {
                let string: String = argument(ctx, &stack, 1)?;
                check(!is_continuation(string.as_bytes(), 0), 1, INVALID)?;
                let next = if stack.get(1).to_bool() {
                    next_lax
                } else {
                    next_strict
                };
                stack.replace(ctx, (next, string, 0));
                Ok(CallbackReturn::Return)
            },
        ),
    );

    utf8.set_field(
        ctx,
        "len",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let string: String = argument(ctx, &stack, 1)?;
            let bytes = string.as_bytes();
            let start: Option<Integer> = argument(ctx, &stack, 2)?;
            let start = position(start.unwrap_or(1), bytes.len());
            let end: Option<Integer> = argument(ctx, &stack, 3)?;
            let end = position(end.unwrap_or(-1), bytes.len());
            let lax = stack.get(3).to_bool();
            check(
                (1..=bytes.len() + 1).contains(&start),
                2,
                "initial position out of bounds",
            )?;
            check(end <= bytes.len(), 3, "final position out of bounds")?;

            let mut count: Integer = 0;
            let mut index = start - 1;
            while index < end {
                let Some((_, len)) = decode(&bytes[index..], lax) else {
                    stack.replace(ctx, (Value::Nil, index as Integer + 1));
                    return Ok(CallbackReturn::Return);
                };
                count += 1;
                index += len;
            }
            stack.replace(ctx, count);
            Ok(CallbackReturn::Return)
        }),
    );

    utf8.set_field(
        ctx,
        "offset",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let string: String = argument(ctx, &stack, 1)?;
            let n: Integer = argument(ctx, &stack, 2)?;
            let start: Option<Integer> = argument(ctx, &stack, 3)?;
            let offset = offset(string.as_bytes(), n, start)?;
            stack.replace(ctx, offset.map(|index| index as Integer + 1));
            Ok(CallbackReturn::Return)
        }),
    );

    ctx.set_global("utf8", utf8);
}

/// Returns the index of the first byte of the character.
fn offset<'gc>(
    bytes: &[u8],
    mut n: Integer,
    start: Option<Integer>,
) -> Result<Option<usize>, Error<'gc>> {
    let default = if n >= 0 { 1 } else { bytes.len() + 1 };
    let start = start.map_or(default, |start| position(start, bytes.len()));
    check(
        (1..=bytes.len() + 1).contains(&start),
        3,
        "position out of bounds",
    )?;
    let mut index = start - 1;

    if n == 0 {
        while index > 0 && is_continuation(bytes, index) {
            index -= 1;
        }
        return Ok(Some(index));
    }
    if is_continuation(bytes, index) {
        return Err(ErrorMessage("initial position is a continuation byte").into());
    }
    if n > 0 {
        // The first one is already at this position.
        n -= 1;
        while n > 0 && index < bytes.len() {
            index += 1;
            while is_continuation(bytes, index) {
                index += 1;
            }
            n -= 1;
        }
    } else {
        while n < 0 && index > 0 {
            index -= 1;
            while index > 0 && is_continuation(bytes, index) {
                index -= 1;
            }
            n += 1;
        }
    }
    Ok((n == 0).then_some(index))
}
