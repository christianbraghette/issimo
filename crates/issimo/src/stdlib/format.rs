//! `string.format` and `string.rep`.

use core::{fmt::Write, pin::Pin, str};

use issimo_gc::Collect;

use crate::{
    error::ErrorMessage,
    meta_ops::{self, MetaResult},
    num::{write_general, Unsigned},
    thread::string_error,
    value::ByteWriter,
    BoxSequence, Callback, CallbackReturn, Context, Error, Execution, Integer, Number, Sequence,
    SequencePoll, Stack, String, Table, TypeError, Value,
};

pub(super) fn load_format<'gc>(ctx: Context<'gc>, string: Table<'gc>) {
    string.set_field(
        ctx,
        "format",
        Callback::from_fn(&ctx, |ctx, exec, stack| {
            let mut format = Format {
                argument: 0,
                called_with: None,
            };
            // Only these can have a metamethod that has to be called.
            let has_objects = (0..stack.len())
                .any(|i| matches!(stack.get(i), Value::Table(_) | Value::UserData(_)));
            if !has_objects
                && matches!(
                    Pin::new(&mut format).poll(ctx, exec, stack)?,
                    SequencePoll::Return
                )
            {
                return Ok(CallbackReturn::Return);
            }
            Ok(CallbackReturn::Sequence(BoxSequence::new(&ctx, format)))
        }),
    );

    string.set_field(
        ctx,
        "rep",
        Callback::from_fn(&ctx, |ctx, mut exec, mut stack| {
            let (string, count, separator): (String, Integer, Option<String>) =
                stack.consume(ctx)?;
            let separator_bytes = separator.map_or(&b""[..], |s| s.as_bytes());
            let count_usize = usize::try_from(count).unwrap_or(0);
            let len = string
                .as_bytes()
                .len()
                .checked_add(separator_bytes.len())
                .and_then(|len| len.checked_mul(count_usize))
                .filter(|&len| Integer::try_from(len).is_ok())
                .map(|len| len.saturating_sub(separator_bytes.len()))
                .ok_or(ErrorMessage("resulting string too large"))?;
            let result = ctx.try_build_string(len, |buffer| {
                let mut writer = ByteWriter(buffer);
                // Nothing to do for empty strings, which may have a very large count
                for i in 0..if len == 0 { 0 } else { count_usize } {
                    if i > 0 {
                        writer.write_bytes(separator_bytes);
                    }
                    writer.write_bytes(string.as_bytes());
                }
            });
            exec.fuel()
                .consume(i32::try_from(len / 64).unwrap_or(i32::MAX));
            match result {
                Ok(result) => {
                    stack.replace(ctx, result);
                    Ok(CallbackReturn::Return)
                }
                Err(_) => {
                    stack.replace(ctx, (string, count, separator));
                    Ok(CallbackReturn::Retry)
                }
            }
        }),
    );
}

/// The longest item is `%.99f` with the largest number.
const MAX_ITEM: usize = 160;

#[derive(Debug, Copy, Clone, Default)]
struct Spec {
    left: bool,
    plus: bool,
    space: bool,
    alternate: bool,
    zero: bool,
    width: usize,
    precision: Option<usize>,
    conversion: u8,
    /// The length of everything after the `%`.
    len: usize,
}

/// Read what follows after a `%`.
fn read_spec(format: &[u8]) -> Option<Spec> {
    // Like in PUC-Rio Lua, this is an error even if the flags are repeated.
    let span = format
        .iter()
        .take_while(|c| matches!(c, b'-' | b'+' | b' ' | b'#' | b'0'..=b'9' | b'.'))
        .count();
    if span >= 21 {
        return None;
    }
    let mut spec = Spec::default();
    let mut i = 0;
    loop {
        match format.get(i)? {
            b'-' => spec.left = true,
            b'+' => spec.plus = true,
            b' ' => spec.space = true,
            b'#' => spec.alternate = true,
            b'0' => spec.zero = true,
            _ => break,
        }
        i += 1;
    }
    // At most two digits
    let number = |i: &mut usize| {
        let mut n = 0;
        for _ in 0..2 {
            match format.get(*i) {
                Some(c) if c.is_ascii_digit() => {
                    n = n * 10 + (c - b'0') as usize;
                    *i += 1;
                }
                _ => break,
            }
        }
        n
    };
    spec.width = number(&mut i);
    if format.get(i) == Some(&b'.') {
        i += 1;
        spec.precision = Some(number(&mut i));
    }
    spec.conversion = *format.get(i)?;
    spec.len = i + 1;

    // Not all combinations are allowed
    let has_number_flags = spec.plus || spec.space;
    let is_valid = match spec.conversion {
        b'd' | b'i' => !spec.alternate,
        // No `F`, like in PUC-Rio Lua.
        b'a' | b'A' | b'e' | b'E' | b'f' | b'g' | b'G' => true,
        b'o' | b'x' | b'X' => !has_number_flags,
        b'u' => !has_number_flags && !spec.alternate,
        b'c' | b'p' => {
            !has_number_flags && !spec.alternate && !spec.zero && spec.precision.is_none()
        }
        b's' => !has_number_flags && !spec.alternate && !spec.zero,
        b'q' => true,
        _ => false,
    };
    is_valid.then_some(spec)
}

/// First converts all of the arguments for `%s` into strings, which may call metamethods. After that, the
/// result is written directly into a new string.
#[derive(Collect)]
#[collect(require_static)]
struct Format {
    /// The index of the argument that has been converted last.
    argument: usize,
    /// The number of arguments if there is a return value of `__tostring` after them.
    called_with: Option<usize>,
}

impl<'gc> Sequence<'gc> for Format {
    fn message_handler(self: Pin<&mut Self>) -> crate::MessageHandler<'gc> {
        crate::MessageHandler::Propagate
    }

    fn poll(
        mut self: Pin<&mut Self>,
        ctx: Context<'gc>,
        mut exec: Execution<'gc, '_>,
        mut stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        let format = match stack.get(0).into_string(ctx) {
            Some(format) => format,
            None => {
                let found = if stack.is_empty() {
                    "no value"
                } else {
                    stack.get(0).type_name()
                };
                return Err(TypeError::new("string", found).with_argument(1).into());
            }
        };
        let bytes = format.as_bytes();

        if let Some(arguments) = self.called_with.take() {
            let Some(string) = stack.get(arguments).into_string(ctx) else {
                return Err(ErrorMessage("'__tostring' must return a string").into());
            };
            stack[self.argument] = string.into();
            stack.resize(arguments);
        }

        // Convert the arguments
        let mut i = 0;
        let mut argument = 0;
        while let Some(next) = bytes[i..].iter().position(|&c| c == b'%') {
            i += next + 1;
            if bytes.get(i) == Some(&b'%') {
                i += 1;
                continue;
            }
            let Some(spec) = read_spec(&bytes[i..]) else {
                return Err(invalid_conversion(ctx, &exec, &bytes[i..]));
            };
            i += spec.len;
            argument += 1;
            if argument >= stack.len() {
                return Err(
                    TypeError::invalid_argument(argument_index(argument), "no value").into(),
                );
            }
            if argument <= self.argument {
                continue;
            }

            let value = stack.get(argument);
            if spec.conversion == b's' && !matches!(value, Value::String(_)) {
                match meta_ops::tostring(ctx, value)? {
                    MetaResult::Value(v) => stack[argument] = v,
                    MetaResult::Call(call) => {
                        let arguments = stack.len();
                        self.argument = argument;
                        self.called_with = Some(arguments);
                        stack.extend(call.args);
                        return Ok(SequencePoll::Call {
                            function: call.function,
                            bottom: arguments,
                        });
                    }
                }
            } else {
                check_argument(spec, value, argument)?;
            }
            if let (b's', true, Value::String(s)) =
                (spec.conversion, spec.len > 1, stack.get(argument))
            {
                if s.as_bytes().contains(&0) {
                    return Err(TypeError::invalid_argument(
                        argument_index(argument),
                        "string contains zeros",
                    )
                    .into());
                }
            }
            self.argument = argument;
        }

        // Nothing can fail after this point, except for allocating memory.
        let mut counter = Counter(0);
        write_format(&mut counter, bytes, &stack);
        let len = counter.0;
        exec.fuel()
            .consume(i32::try_from(len / 16).unwrap_or(i32::MAX));
        let result = ctx.try_build_string(len, |buffer| {
            let mut writer = ByteWriter(buffer);
            write_format(&mut writer, bytes, &stack);
        });
        match result {
            Ok(result) => {
                stack.replace(ctx, result);
                Ok(SequencePoll::Return)
            }
            Err(_) if ctx.should_retry_allocation() => {
                exec.fuel().interrupt();
                Ok(SequencePoll::Pending)
            }
            Err(_) => Err(ctx.memory_error()),
        }
    }
}

fn argument_index(argument: usize) -> u8 {
    u8::try_from(argument + 1).unwrap_or(u8::MAX)
}

#[cold]
fn invalid_conversion<'gc>(
    ctx: Context<'gc>,
    exec: &Execution<'gc, '_>,
    format: &[u8],
) -> Error<'gc> {
    let end = format
        .iter()
        .position(|c| !matches!(c, b'-' | b'+' | b' ' | b'#' | b'0'..=b'9' | b'.'))
        .map_or(format.len(), |i| i + 1);
    // The same limit as in PUC-Rio Lua.
    let message = if end >= 22 {
        string_error(ctx, format_args!("invalid format (too long)"))
    } else {
        let text = crate::string_utils::display_utf8_lossy(&format[..end]);
        string_error(
            ctx,
            format_args!("invalid conversion '%{text}' to 'format'"),
        )
    };
    match message {
        Error::Lua(err) => exec.error_with_position(ctx, err.0, 1),
        err => err,
    }
}

fn check_argument<'gc>(spec: Spec, value: Value<'gc>, argument: usize) -> Result<(), Error<'gc>> {
    let index = argument_index(argument);
    match spec.conversion {
        b'd' | b'i' | b'u' | b'o' | b'x' | b'X' | b'c' => {
            if value.to_integer().is_none() {
                return Err(if value.to_number().is_some() {
                    TypeError::invalid_argument(index, "number has no integer representation")
                } else {
                    TypeError::new("number", value.type_name()).with_argument(index)
                }
                .into());
            }
        }
        b'a' | b'A' | b'e' | b'E' | b'f' | b'F' | b'g' | b'G' => {
            if value.to_number().is_none() {
                return Err(TypeError::new("number", value.type_name())
                    .with_argument(index)
                    .into());
            }
        }
        b'q' => {
            if spec.len != 1 {
                return Err(ErrorMessage("specifier '%q' cannot have modifiers").into());
            }
            if value.to_constant().is_none() {
                return Err(TypeError::invalid_argument(index, "value has no literal form").into());
            }
        }
        _ => {}
    }
    Ok(())
}

/// Something that bytes can be written to.
trait Output {
    fn write(&mut self, bytes: &[u8]);

    fn pad(&mut self, byte: u8, count: usize) {
        for _ in 0..count {
            self.write(&[byte]);
        }
    }
}

struct Counter(usize);

impl Output for Counter {
    fn write(&mut self, bytes: &[u8]) {
        self.0 = self.0.saturating_add(bytes.len());
    }
}

impl Output for ByteWriter<'_> {
    fn write(&mut self, bytes: &[u8]) {
        self.write_bytes(bytes);
    }
}

/// The format and all of its arguments must have been checked before.
fn write_format(output: &mut impl Output, format: &[u8], stack: &Stack<'_, '_>) {
    let mut rest = format;
    let mut argument = 0;
    while let Some(i) = rest.iter().position(|&c| c == b'%') {
        output.write(&rest[..i]);
        rest = &rest[i + 1..];
        if rest.first() == Some(&b'%') {
            output.write(b"%");
            rest = &rest[1..];
            continue;
        }
        let Some(spec) = read_spec(rest) else {
            return;
        };
        rest = &rest[spec.len..];
        argument += 1;
        write_item(output, spec, stack.get(argument));
    }
    output.write(rest);
}

fn write_item(output: &mut impl Output, spec: Spec, value: Value<'_>) {
    let mut buffer = [0; MAX_ITEM];
    let mut writer = ByteWriter(&mut buffer);
    match spec.conversion {
        b'd' | b'i' => {
            let n = value.to_integer().unwrap_or(0);
            let _ = write!(writer, "{}", n.unsigned_abs());
            let unused = writer.0.len();
            let digits = &buffer[..MAX_ITEM - unused];
            // Zero with a precision of zero has no digits
            let digits = if n == 0 && spec.precision == Some(0) {
                &[]
            } else {
                digits
            };
            write_number(output, spec, sign(spec, n < 0), b"", digits, true);
        }
        b'u' | b'o' | b'x' | b'X' => {
            let n = value.to_integer().unwrap_or(0) as Unsigned;
            let _ = match spec.conversion {
                b'u' => write!(writer, "{n}"),
                b'o' => write!(writer, "{n:o}"),
                b'x' => write!(writer, "{n:x}"),
                _ => write!(writer, "{n:X}"),
            };
            let unused = writer.0.len();
            let digits = &buffer[..MAX_ITEM - unused];
            let digits = if n == 0 && spec.precision == Some(0) {
                &[]
            } else {
                digits
            };
            let prefix: &[u8] = match spec.conversion {
                _ if !spec.alternate || n == 0 => b"",
                b'u' => b"",
                b'o' => b"0",
                b'x' => b"0x",
                _ => b"0X",
            };
            write_number(output, spec, b"", prefix, digits, true);
        }
        b'a' | b'A' | b'e' | b'E' | b'f' | b'F' | b'g' | b'G' => {
            let n = value.to_number().unwrap_or(0.0);
            let sign = sign(spec, n.is_sign_negative());
            let precision = spec.precision.unwrap_or(6);
            let mut prefix: &[u8] = b"";
            let is_finite = n.is_finite();
            let n = n.abs();
            if !is_finite {
                writer.write_bytes(if n.is_nan() { b"nan" } else { b"inf" });
            } else {
                let _ = match spec.conversion.to_ascii_lowercase() {
                    b'f' => {
                        let result = write!(writer, "{n:.precision$}");
                        if precision == 0 && spec.alternate {
                            writer.write_bytes(b".");
                        }
                        result
                    }
                    b'e' => write_exponent(&mut writer, n, precision, spec.alternate),
                    b'g' => write_general(&mut writer, n, precision.max(1), spec.alternate),
                    _ => {
                        prefix = b"0x";
                        write_hex(&mut writer, n, spec.precision)
                    }
                };
            }
            let unused = writer.0.len();
            let digits = &mut buffer[..MAX_ITEM - unused];
            if spec.conversion.is_ascii_uppercase() {
                digits.make_ascii_uppercase();
                if !prefix.is_empty() {
                    prefix = b"0X";
                }
            }
            let spec = Spec {
                precision: None,
                zero: spec.zero && is_finite,
                ..spec
            };
            write_number(output, spec, sign, prefix, digits, false);
        }
        b'c' => write_padded(output, spec, &[value.to_integer().unwrap_or(0) as u8]),
        b's' => {
            if let Value::String(s) = value {
                let s = s.as_bytes();
                let len = spec.precision.map_or(s.len(), |p| p.min(s.len()));
                write_padded(output, spec, &s[..len]);
            }
        }
        b'p' => {
            match value.object_id() {
                Some(id) => {
                    let _ = write!(writer, "{id:p}");
                }
                None => writer.write_bytes(b"(null)"),
            }
            let unused = writer.0.len();
            write_padded(output, spec, &buffer[..MAX_ITEM - unused]);
        }
        b'q' => write_literal(output, value),
        _ => {}
    }
}

fn sign(spec: Spec, is_negative: bool) -> &'static [u8] {
    if is_negative {
        b"-"
    } else if spec.plus {
        b"+"
    } else if spec.space {
        b" "
    } else {
        b""
    }
}

fn write_padded(output: &mut impl Output, spec: Spec, text: &[u8]) {
    let padding = spec.width.saturating_sub(text.len());
    if !spec.left {
        output.pad(b' ', padding);
    }
    output.write(text);
    if spec.left {
        output.pad(b' ', padding);
    }
}

fn write_number(
    output: &mut impl Output,
    spec: Spec,
    sign: &[u8],
    prefix: &[u8],
    digits: &[u8],
    is_integer: bool,
) {
    let zeros = spec.precision.unwrap_or(0).saturating_sub(digits.len());
    let len = sign.len() + prefix.len() + zeros + digits.len();
    let padding = spec.width.saturating_sub(len);
    // A precision disables this for integers
    let zero_padded = spec.zero && !spec.left && !(is_integer && spec.precision.is_some());
    if !spec.left && !zero_padded {
        output.pad(b' ', padding);
    }
    output.write(sign);
    output.write(prefix);
    output.pad(b'0', if zero_padded { padding } else { zeros });
    output.write(digits);
    if spec.left {
        output.pad(b' ', padding);
    }
}

/// `%e` of a positive number, C always has at least two digits in the exponent.
fn write_exponent(
    writer: &mut ByteWriter<'_>,
    n: Number,
    precision: usize,
    alternate: bool,
) -> core::fmt::Result {
    let mut buffer = [0; MAX_ITEM];
    let mut temporary = ByteWriter(&mut buffer);
    write!(temporary, "{n:.precision$e}")?;
    let unused = temporary.0.len();
    let text = str::from_utf8(&buffer[..MAX_ITEM - unused]).map_err(|_| core::fmt::Error)?;
    let (digits, exponent) = text.split_once('e').ok_or(core::fmt::Error)?;
    let exponent: i32 = exponent.parse().map_err(|_| core::fmt::Error)?;
    writer.write_str(digits)?;
    if alternate && precision == 0 {
        writer.write_str(".")?;
    }
    let sign = if exponent < 0 { '-' } else { '+' };
    write!(writer, "e{sign}{:02}", exponent.unsigned_abs())
}

/// `%a` of a positive number, without the prefix. C converts all floats to `double`, for which every `f32`
/// is a normal number.
fn write_hex(
    writer: &mut ByteWriter<'_>,
    n: Number,
    precision: Option<usize>,
) -> core::fmt::Result {
    /// The number of digits after the point
    const DIGITS: usize = 13;

    let bits = (n as f64).to_bits();
    let mut mantissa = bits & ((1 << 52) - 1);
    let mut exponent = (bits >> 52) as i32 - 1023;
    if n == 0.0 {
        exponent = 0;
    } else {
        mantissa |= 1 << 52;
    }

    let mut digits = DIGITS;
    match precision {
        Some(precision) if precision < DIGITS => {
            // Round to even
            let shift = (DIGITS - precision) * 4;
            let rest = mantissa & ((1 << shift) - 1);
            let half = 1 << (shift - 1);
            mantissa >>= shift;
            if rest > half || (rest == half && mantissa & 1 != 0) {
                mantissa += 1;
            }
            digits = precision;
        }
        Some(_) => {}
        None => {
            while digits > 0 && mantissa & 0xf == 0 {
                mantissa >>= 4;
                digits -= 1;
            }
        }
    }
    let first = mantissa >> (digits * 4);
    write!(writer, "{first:x}")?;
    if precision.unwrap_or(digits) > 0 {
        let rest = mantissa & ((1 << (digits * 4)) - 1);
        writer.write_str(".")?;
        if digits > 0 {
            write!(writer, "{rest:0digits$x}")?;
        }
        for _ in digits..precision.unwrap_or(digits) {
            writer.write_str("0")?;
        }
    }
    write!(writer, "p{exponent:+}")
}

/// Write a value in a way that can be read again as source code.
fn write_literal(output: &mut impl Output, value: Value<'_>) {
    match value {
        Value::String(s) => {
            output.write(b"\"");
            let bytes = s.as_bytes();
            for (i, &c) in bytes.iter().enumerate() {
                match c {
                    b'"' | b'\\' | b'\n' => output.write(&[b'\\', c]),
                    c if c.is_ascii_control() => {
                        let digits = [b'\\', b'0' + c / 100, b'0' + c / 10 % 10, b'0' + c % 10];
                        let is_next_digit = bytes.get(i + 1).is_some_and(|c| c.is_ascii_digit());
                        let skip = if is_next_digit || c >= 100 {
                            0
                        } else if c >= 10 {
                            1
                        } else {
                            2
                        };
                        output.write(b"\\");
                        output.write(&digits[1 + skip..]);
                    }
                    c => output.write(&[c]),
                }
            }
            output.write(b"\"");
        }
        Value::Integer(Integer::MIN) => output.write(b"0x80000000"),
        Value::Number(n) if n.is_nan() => output.write(b"(0/0)"),
        Value::Number(n) if n.is_infinite() => {
            output.write(if n > 0.0 { b"1e9999" } else { b"-1e9999" })
        }
        Value::Number(_) => {
            let spec = Spec {
                conversion: b'a',
                ..Spec::default()
            };
            write_item(output, spec, value);
        }
        value => {
            let mut buffer = [0; 16];
            let mut writer = ByteWriter(&mut buffer);
            let _ = write!(writer, "{}", value.display());
            let unused = writer.0.len();
            output.write(&buffer[..buffer.len() - unused]);
        }
    }
}
