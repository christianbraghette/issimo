//! `string.pack`, `string.packsize`, and `string.unpack`.
//!
//! The native sizes are those of a 32-bit system on every platform, so that the result is also the same on a
//! computer.

use crate::{
    error::ErrorMessage, num::Unsigned, thread::string_error, value::ByteWriter, Callback,
    CallbackReturn, Context, Error, Execution, FromValue, Integer, Number, Stack, String, Table,
    TypeError, Value,
};

/// Size of `Integer`, and also of `int`, `long`, and `size_t`
const INTEGER_SIZE: usize = size_of::<Integer>();
const MAX_INTEGER_SIZE: usize = 16;
const NATIVE_ALIGN: usize = 8;
/// The length of every string has to fit into an integer.
const MAX_SIZE: usize = Integer::MAX as usize;

#[derive(Copy, Clone, Eq, PartialEq)]
enum Kind {
    Int,
    Unsigned,
    Float,
    Double,
    /// A string with a fixed size
    Char,
    /// A string after its length
    String,
    ZeroTerminated,
    Padding,
    Align,
    /// Only changes the configuration
    None,
}

enum PackError {
    /// The index of the argument and the message
    Argument(usize, &'static str),
    Type(TypeError),
    Message(&'static str),
    InvalidOption(u8),
    IntegerSize(usize),
    IntegerTooLarge(usize),
}

impl From<TypeError> for PackError {
    fn from(err: TypeError) -> Self {
        PackError::Type(err)
    }
}

impl PackError {
    #[cold]
    fn into_error<'gc>(self, ctx: Context<'gc>, exec: Execution<'gc, '_>) -> Error<'gc> {
        let err = match self {
            PackError::Argument(index, message) => {
                return TypeError::invalid_argument(argument_index(index), message).into()
            }
            PackError::Type(err) => return err.into(),
            PackError::Message(message) => return ErrorMessage(message).into(),
            PackError::InvalidOption(option) => string_error(
                ctx,
                format_args!("invalid format option '{}'", option.escape_ascii()),
            ),
            PackError::IntegerSize(size) => string_error(
                ctx,
                format_args!("integral size ({size}) out of limits [1,{MAX_INTEGER_SIZE}]"),
            ),
            PackError::IntegerTooLarge(size) => string_error(
                ctx,
                format_args!("{size}-byte integer does not fit into Lua Integer"),
            ),
        };
        match err {
            Error::Lua(err) => exec.error_with_position(ctx, err.0, 1),
            err => err,
        }
    }
}

pub(super) fn argument_index(index: usize) -> u8 {
    u8::try_from(index).unwrap_or(u8::MAX)
}

/// The argument with the given index, which starts at 1.
pub(super) fn argument<'gc, T: FromValue<'gc>>(
    ctx: Context<'gc>,
    stack: &Stack<'gc, '_>,
    index: usize,
) -> Result<T, TypeError> {
    T::from_value(ctx, stack.get(index - 1)).map_err(|mut err| {
        if index > stack.len() && !err.expected.is_empty() {
            err.found = "no value";
        }
        err.with_argument(argument_index(index))
    })
}

struct Item {
    kind: Kind,
    /// Zero bytes for the alignment, which are before the item
    padding: usize,
    /// Without the contents of `Kind::String` and `Kind::ZeroTerminated`
    size: usize,
}

struct Parser<'a> {
    format: &'a [u8],
    little_endian: bool,
    max_align: usize,
}

impl<'a> Parser<'a> {
    fn new(format: &'a [u8]) -> Self {
        Self {
            format,
            little_endian: cfg!(target_endian = "little"),
            max_align: 1,
        }
    }

    fn number(&mut self) -> Option<usize> {
        let mut result = None;
        while let [digit @ b'0'..=b'9', rest @ ..] = self.format {
            let number = result.unwrap_or(0);
            if number > (MAX_SIZE - 9) / 10 {
                break;
            }
            result = Some(number * 10 + usize::from(digit - b'0'));
            self.format = rest;
        }
        result
    }

    fn integer_size(&mut self, default: usize) -> Result<usize, PackError> {
        match self.number().unwrap_or(default) {
            size @ 1..=MAX_INTEGER_SIZE => Ok(size),
            size => Err(PackError::IntegerSize(size)),
        }
    }

    fn option(&mut self) -> Result<Option<(Kind, usize)>, PackError> {
        let Some((&option, rest)) = self.format.split_first() else {
            return Ok(None);
        };
        self.format = rest;
        Ok(Some(match option {
            b'b' => (Kind::Int, 1),
            b'B' => (Kind::Unsigned, 1),
            b'h' => (Kind::Int, 2),
            b'H' => (Kind::Unsigned, 2),
            b'l' | b'j' => (Kind::Int, INTEGER_SIZE),
            b'L' | b'J' | b'T' => (Kind::Unsigned, INTEGER_SIZE),
            b'i' => (Kind::Int, self.integer_size(INTEGER_SIZE)?),
            b'I' => (Kind::Unsigned, self.integer_size(INTEGER_SIZE)?),
            b'f' | b'n' => (Kind::Float, size_of::<Number>()),
            b'd' => (Kind::Double, size_of::<f64>()),
            b's' => (Kind::String, self.integer_size(INTEGER_SIZE)?),
            b'c' => {
                let size = self.number();
                let error = PackError::Message("missing size for format option 'c'");
                (Kind::Char, size.ok_or(error)?)
            }
            b'z' => (Kind::ZeroTerminated, 0),
            b'x' => (Kind::Padding, 1),
            b'X' => (Kind::Align, 0),
            b' ' => (Kind::None, 0),
            b'<' => {
                self.little_endian = true;
                (Kind::None, 0)
            }
            b'>' => {
                self.little_endian = false;
                (Kind::None, 0)
            }
            b'=' => {
                self.little_endian = cfg!(target_endian = "little");
                (Kind::None, 0)
            }
            b'!' => {
                self.max_align = self.integer_size(NATIVE_ALIGN)?;
                (Kind::None, 0)
            }
            option => return Err(PackError::InvalidOption(option)),
        }))
    }

    /// The next item, if everything before it has the given length.
    fn next(&mut self, position: usize) -> Result<Option<Item>, PackError> {
        let Some((kind, size)) = self.option()? else {
            return Ok(None);
        };
        let align = match kind {
            Kind::Align => match self.option()? {
                Some((kind, align)) if kind != Kind::Char && align != 0 => align,
                _ => return Err(PackError::Argument(1, "invalid next option for option 'X'")),
            },
            Kind::Char => 1,
            _ => size,
        };
        let align = align.min(self.max_align);
        let mut padding = 0;
        if align > 1 {
            if !align.is_power_of_two() {
                let message = "format asks for alignment not power of 2";
                return Err(PackError::Argument(1, message));
            }
            padding = position.wrapping_neg() & (align - 1);
        }
        Ok(Some(Item {
            kind,
            padding,
            size,
        }))
    }
}

/// Both numbers are at most `MAX_SIZE`, except for the small padding.
fn add_size(total: usize, size: usize) -> Option<usize> {
    total.checked_add(size).filter(|&total| total <= MAX_SIZE)
}

/// Checks all arguments and converts them to the required types. Returns the length of the result.
fn check_arguments<'gc>(
    ctx: Context<'gc>,
    format: String<'gc>,
    stack: &mut Stack<'gc, '_>,
) -> Result<usize, PackError> {
    let mut parser = Parser::new(format.as_bytes());
    let mut total = 0;
    let mut index = 1;
    while let Some(Item {
        kind,
        padding,
        size,
    }) = parser.next(total)?
    {
        let mut content = 0;
        let value: Value = match kind {
            Kind::Padding | Kind::Align | Kind::None => Value::Nil,
            Kind::Int | Kind::Unsigned => {
                index += 1;
                let n: Integer = argument(ctx, stack, index)?;
                if size < INTEGER_SIZE {
                    if kind == Kind::Int {
                        let limit = 1 << (size * 8 - 1);
                        if !(-limit..limit).contains(&n) {
                            return Err(PackError::Argument(index, "integer overflow"));
                        }
                    } else if n as Unsigned >= 1 << (size * 8) {
                        return Err(PackError::Argument(index, "unsigned overflow"));
                    }
                }
                n.into()
            }
            Kind::Float | Kind::Double => {
                index += 1;
                Value::Number(argument(ctx, stack, index)?)
            }
            Kind::Char | Kind::String | Kind::ZeroTerminated => {
                index += 1;
                let string: String = argument(ctx, stack, index)?;
                let bytes = string.as_bytes();
                let error = match kind {
                    Kind::Char => (bytes.len() > size).then_some("string longer than given size"),
                    Kind::String => {
                        content = bytes.len();
                        (size < INTEGER_SIZE && content >= 1 << (size * 8))
                            .then_some("string length does not fit in given size")
                    }
                    _ => {
                        content = bytes.len() + 1;
                        bytes.contains(&0).then_some("string contains zeros")
                    }
                };
                if let Some(message) = error {
                    return Err(PackError::Argument(index, message));
                }
                string.into()
            }
        };
        if !value.is_nil() {
            stack[index - 1] = value;
        }
        total = add_size(total, padding)
            .and_then(|total| add_size(total, size))
            .and_then(|total| add_size(total, content))
            .ok_or(PackError::Message("resulting string too large"))?;
    }
    Ok(total)
}

/// The arguments must have been checked, and the buffer must be filled with zeros.
fn write_items<'gc>(format: &[u8], stack: &Stack<'gc, '_>, buffer: &mut [u8]) {
    let len = buffer.len();
    let mut writer = ByteWriter(buffer);
    let mut parser = Parser::new(format);
    let mut arguments = stack.into_iter().skip(1);
    while let Ok(Some(item)) = parser.next(len - writer.0.len()) {
        skip(&mut writer, item.padding);
        let size = item.size;
        let little_endian = parser.little_endian;
        match item.kind {
            Kind::Padding | Kind::Align | Kind::None => skip(&mut writer, size),
            kind => match (kind, arguments.next().unwrap_or_default()) {
                (_, Value::Integer(n)) => write_integer(&mut writer, n, size, little_endian, kind),
                (Kind::Double, Value::Number(n)) => {
                    write_bytes(&mut writer, f64::from(n).to_le_bytes(), little_endian)
                }
                (_, Value::Number(n)) => {
                    write_bytes(&mut writer, n.to_le_bytes(), little_endian);
                }
                (_, Value::String(string)) => {
                    let string = string.as_bytes();
                    if kind == Kind::String {
                        let len = string.len() as Integer;
                        write_integer(&mut writer, len, size, little_endian, kind);
                    }
                    writer.write_bytes(string);
                    match kind {
                        Kind::Char => skip(&mut writer, size - string.len()),
                        Kind::ZeroTerminated => skip(&mut writer, 1),
                        _ => {}
                    }
                }
                _ => unreachable!("the arguments are checked"),
            },
        }
    }
}

/// Keep the zeros that are already in the buffer.
fn skip(writer: &mut ByteWriter<'_>, len: usize) {
    writer.0 = &mut core::mem::take(&mut writer.0)[len..];
}

fn write_bytes<const N: usize>(writer: &mut ByteWriter<'_>, mut le: [u8; N], little_endian: bool) {
    if !little_endian {
        le.reverse();
    }
    writer.write_bytes(&le);
}

fn write_integer(
    writer: &mut ByteWriter<'_>,
    n: Integer,
    size: usize,
    little_endian: bool,
    kind: Kind,
) {
    let fill = if kind == Kind::Int && n < 0 { 0xff } else { 0 };
    let mut bytes = [fill; MAX_INTEGER_SIZE];
    bytes[..INTEGER_SIZE].copy_from_slice(&n.to_le_bytes());
    let bytes = &mut bytes[..size];
    if !little_endian {
        bytes.reverse();
    }
    writer.write_bytes(bytes);
}

fn read_bytes<const N: usize>(bytes: &[u8], little_endian: bool) -> [u8; N] {
    let mut result = [0; N];
    result.copy_from_slice(bytes);
    if !little_endian {
        result.reverse();
    }
    result
}

/// Returns `None` if the integer is too large.
fn read_integer(bytes: &[u8], little_endian: bool, signed: bool) -> Option<Integer> {
    // The least significant byte is the first one.
    let byte = |i: usize| {
        bytes[if little_endian {
            i
        } else {
            bytes.len() - 1 - i
        }]
    };
    let is_negative = signed && byte(bytes.len().min(INTEGER_SIZE) - 1) >= 0x80;
    let fill = if is_negative { 0xff } else { 0 };
    let mut result = [fill; INTEGER_SIZE];
    for i in 0..bytes.len() {
        match result.get_mut(i) {
            Some(b) => *b = byte(i),
            None if byte(i) == fill => {}
            None => return None,
        }
    }
    Some(Integer::from_le_bytes(result))
}

enum UnpackError {
    Pack(PackError),
    OutOfMemory,
}

impl<E: Into<PackError>> From<E> for UnpackError {
    fn from(err: E) -> Self {
        UnpackError::Pack(err.into())
    }
}

/// Pushes all results, after the arguments that are already there.
fn unpack<'gc>(ctx: Context<'gc>, stack: &mut Stack<'gc, '_>) -> Result<(), UnpackError> {
    const TOO_SHORT: PackError = PackError::Argument(2, "data string too short");

    let format: String = argument(ctx, stack, 1)?;
    let data: String = argument(ctx, stack, 2)?;
    let start: Option<Integer> = argument(ctx, stack, 3)?;
    let data = data.as_bytes();
    let mut position = match start.unwrap_or(1) {
        i @ 1.. => i as usize - 1,
        0 => 0,
        i => data.len().saturating_sub(i.unsigned_abs() as usize),
    };
    if position > data.len() {
        return Err(PackError::Argument(3, "initial position out of string").into());
    }

    let mut parser = Parser::new(format.as_bytes());
    while let Some(Item {
        kind,
        padding,
        size,
    }) = parser.next(position)?
    {
        let little_endian = parser.little_endian;
        let rest = data[position..].get(padding..).ok_or(TOO_SHORT)?;
        let bytes = rest.get(..size).ok_or(TOO_SHORT)?;
        position += padding + size;
        let string = |bytes: &[u8]| {
            ctx.try_build_string(bytes.len(), |buffer| buffer.copy_from_slice(bytes))
                .map(Value::String)
                .map_err(|_| UnpackError::OutOfMemory)
        };
        let value = match kind {
            Kind::Padding | Kind::Align | Kind::None => continue,
            Kind::Int | Kind::Unsigned => read_integer(bytes, little_endian, kind == Kind::Int)
                .ok_or(PackError::IntegerTooLarge(size))?
                .into(),
            Kind::Float => Value::Number(Number::from_le_bytes(read_bytes(bytes, little_endian))),
            Kind::Double => {
                Value::Number(f64::from_le_bytes(read_bytes(bytes, little_endian)) as Number)
            }
            Kind::Char => string(bytes)?,
            Kind::String => {
                let len = read_integer(bytes, little_endian, false)
                    .ok_or(PackError::IntegerTooLarge(size))?;
                let content = rest[size..].get(..len as Unsigned as usize);
                let content = content.ok_or(TOO_SHORT)?;
                position += content.len();
                string(content)?
            }
            Kind::ZeroTerminated => {
                let len = rest.iter().position(|&b| b == 0);
                let message = "unfinished string for format 'z'";
                let len = len.ok_or(PackError::Argument(2, message))?;
                position += len + 1;
                string(&rest[..len])?
            }
        };
        stack.try_reserve(1).map_err(|_| UnpackError::OutOfMemory)?;
        stack.push_back(value);
    }
    stack.try_reserve(1).map_err(|_| UnpackError::OutOfMemory)?;
    stack.push_back(Value::Integer((position + 1) as Integer));
    Ok(())
}

pub(super) fn load_pack<'gc>(ctx: Context<'gc>, string: Table<'gc>) {
    string.set_field(
        ctx,
        "pack",
        Callback::from_fn(&ctx, |ctx, exec, mut stack| {
            let checked = argument(ctx, &stack, 1)
                .map_err(PackError::from)
                .and_then(|format| Ok((format, check_arguments(ctx, format, &mut stack)?)));
            let (format, len) = match checked {
                Ok(checked) => checked,
                Err(err) => return Err(err.into_error(ctx, exec)),
            };
            let Ok(result) = ctx.try_build_string(len, |buffer| {
                write_items(format.as_bytes(), &stack, buffer);
            }) else {
                return Ok(CallbackReturn::Retry);
            };
            stack.replace(ctx, result);
            Ok(CallbackReturn::Return)
        }),
    );

    string.set_field(
        ctx,
        "packsize",
        Callback::from_fn(&ctx, |ctx, exec, mut stack| {
            let size = argument::<String>(ctx, &stack, 1)
                .map_err(PackError::from)
                .and_then(|format| {
                    let mut parser = Parser::new(format.as_bytes());
                    let mut total = 0;
                    while let Some(item) = parser.next(total)? {
                        if matches!(item.kind, Kind::String | Kind::ZeroTerminated) {
                            return Err(PackError::Argument(1, "variable-length format"));
                        }
                        total = add_size(total, item.padding)
                            .and_then(|total| add_size(total, item.size))
                            .ok_or(PackError::Argument(1, "format result too large"))?;
                    }
                    Ok(total as Integer)
                });
            match size {
                Ok(size) => {
                    stack.replace(ctx, size);
                    Ok(CallbackReturn::Return)
                }
                Err(err) => Err(err.into_error(ctx, exec)),
            }
        }),
    );

    string.set_field(
        ctx,
        "unpack",
        Callback::from_fn(&ctx, |ctx, exec, mut stack| {
            let arguments = stack.len();
            match unpack(ctx, &mut stack) {
                Ok(()) => {
                    stack.drain(..arguments);
                    Ok(CallbackReturn::Return)
                }
                Err(UnpackError::OutOfMemory) => {
                    stack.resize(arguments);
                    Ok(CallbackReturn::Retry)
                }
                Err(UnpackError::Pack(err)) => Err(err.into_error(ctx, exec)),
            }
        }),
    );
}
