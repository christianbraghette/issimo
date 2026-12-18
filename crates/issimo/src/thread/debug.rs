//! Turns errors into the same messages that PUC-Rio Lua would create, with the position in the source code
//! and the name of the variable that has caused them.

use core::fmt;

use crate::{
    closure::UpValueState,
    error::{ErrorMessage, LuaError, TypeError},
    meta_ops::{MetaCallError, MetaOperatorError},
    opcode::{OpCode, Operation, RCIndex},
    string_utils::display_utf8_lossy,
    table::{InvalidTableKey, TableError},
    thread::BadThreadMode,
    types::{LineNumber, RegisterIndex, UpValueIndex},
    userdata::BadUserDataType,
    value::{ByteCounter, ByteWriter},
    Closure, Constant, Context, Error, FunctionPrototype, Value,
};

use super::{thread::Frame, VMError};

/// The source line of an opcode, or `None` if line numbers have been stripped.
pub(super) fn line_number(proto: &FunctionPrototype<'_>, opcode: usize) -> Option<LineNumber> {
    let lines = &proto.opcode_line_numbers;
    let i = lines.partition_point(|line| line.opcode as usize <= opcode);
    Some(lines.get(i.checked_sub(1)?)?.line_number)
}

/// A Lua function, and the opcode in it that is currently executed.
#[derive(Copy, Clone)]
pub(super) struct Position<'gc> {
    closure: Closure<'gc>,
    opcode: usize,
}

impl<'gc> Position<'gc> {
    /// Returns `None` if this is not a Lua function.
    pub(super) fn new(frame: Option<&Frame<'gc>>) -> Option<Self> {
        match frame {
            Some(&Frame::Lua { closure, pc, .. }) => Some(Self {
                closure,
                // This has already been incremented.
                opcode: pc.checked_sub(1)?,
            }),
            _ => None,
        }
    }
}

impl<'gc> fmt::Display for Position<'gc> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let proto = self.closure.prototype();
        write!(f, "{}:", proto.chunk_name.display_lossy())?;
        match line_number(&proto, self.opcode) {
            Some(line) => write!(f, "{line}: "),
            None => f.write_str("?: "),
        }
    }
}

/// What is known about a value from the code that has loaded it.
#[derive(Copy, Clone)]
struct Name<'gc> {
    kind: &'static str,
    name: &'gc [u8],
}

impl<'gc> fmt::Display for Name<'gc> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, " ({} '{}')", self.kind, display_utf8_lossy(self.name))
    }
}

impl<'gc> Position<'gc> {
    fn operation(&self, opcode: usize) -> Option<Operation> {
        self.closure
            .prototype()
            .opcodes
            .get(opcode)
            .copied()
            .and_then(OpCode::try_decode)
    }

    fn string_constant(&self, index: usize) -> Option<&'gc [u8]> {
        match self.closure.prototype().constants.get(index) {
            Some(&Constant::String(s)) => Some(s.as_bytes()),
            _ => None,
        }
    }

    /// Find out how the value in a register has been created.
    fn register_name(&self, ctx: Context<'gc>, reg: RegisterIndex) -> Option<Name<'gc>> {
        let mut reg = reg;
        let mut end = self.opcode;
        // Every iteration continues with an earlier opcode.
        let names = self.closure.prototype().names;
        loop {
            if let Some(name) = names.local(reg, end) {
                return Some(Name {
                    kind: "local",
                    name,
                });
            }
            let setter = self.find_setter(reg, end)?;
            let field = |kind, key| match key {
                RCIndex::Constant(c) => Some(Name {
                    kind,
                    name: self.string_constant(c.0 as usize)?,
                }),
                RCIndex::Register(_) => None,
            };
            return match self.operation(setter)? {
                Operation::Move { source, .. } if source.0 < reg.0 => {
                    reg = source;
                    end = setter;
                    continue;
                }
                Operation::GetTable { table, key, .. } => {
                    let is_global = names.local(table, setter) == Some(b"_ENV");
                    field(if is_global { "global" } else { "field" }, key)
                }
                Operation::GetUpTable { table, key, .. } => {
                    let is_global = match names.upvalue(table) {
                        Some(name) => name == b"_ENV",
                        None => self.is_environment(ctx, table),
                    };
                    field(if is_global { "global" } else { "field" }, key)
                }
                Operation::GetUpValue { source, .. } => Some(Name {
                    kind: "upvalue",
                    name: names.upvalue(source)?,
                }),
                Operation::Method { key, .. } => field("method", key),
                Operation::LoadConstant { constant, .. } => Some(Name {
                    kind: "constant",
                    name: self.string_constant(constant.0 as usize)?,
                }),
                _ => None,
            };
        }
    }

    fn is_environment(&self, ctx: Context<'gc>, upvalue: UpValueIndex) -> bool {
        self.closure.upvalues().get(upvalue.0 as usize).is_some_and(
            |u| matches!(u.get(), UpValueState::Closed(Value::Table(t)) if t == ctx.globals()),
        )
    }

    /// The last opcode before `end` which has changed a register, if it is always executed.
    fn find_setter(&self, reg: RegisterIndex, end: usize) -> Option<usize> {
        let mut setter = None;
        // Everything before this opcode may have been skipped.
        let mut jump_target = 0;
        for opcode in 0..end {
            let operation = self.operation(opcode)?;
            let mut jump = |offset: isize| {
                if let Some(target) = (opcode + 1).checked_add_signed(offset) {
                    if target <= end && target > jump_target {
                        jump_target = target;
                    }
                }
            };
            match operation {
                Operation::Jump { offset, .. } => jump(offset as isize),
                Operation::NumericForPrep { jump: offset, .. } => jump(offset as isize),
                Operation::LoadBool {
                    skip_next: true, ..
                } => jump(1),
                _ => {}
            }
            if changes_register(operation, reg.0 as usize) {
                setter = (opcode >= jump_target).then_some(opcode);
            }
        }
        setter
    }

    /// The name of one of the operands of the current opcode.
    fn operand_name(&self, ctx: Context<'gc>, operand: u8) -> Option<Name<'gc>> {
        let index = match self.operation(self.opcode)? {
            Operation::GetTable { table, .. }
            | Operation::SetTable { table, .. }
            | Operation::Method { table, .. } => table.into(),
            Operation::GetUpTable { table, .. } | Operation::SetUpTable { table, .. } => {
                return Some(Name {
                    kind: "upvalue",
                    name: self.closure.prototype().names.upvalue(table)?,
                });
            }
            Operation::Call { func, .. } | Operation::TailCall { func, .. } => func.into(),
            Operation::Length { source, .. }
            | Operation::Minus { source, .. }
            | Operation::BitNot { source, .. } => source.into(),
            Operation::Concat { source, .. } => {
                RegisterIndex(source.0.checked_add(operand)?).into()
            }
            Operation::Add { left, right, .. }
            | Operation::Sub { left, right, .. }
            | Operation::Mul { left, right, .. }
            | Operation::Div { left, right, .. }
            | Operation::IDiv { left, right, .. }
            | Operation::Mod { left, right, .. }
            | Operation::Pow { left, right, .. }
            | Operation::BitAnd { left, right, .. }
            | Operation::BitOr { left, right, .. }
            | Operation::BitXor { left, right, .. }
            | Operation::ShiftLeft { left, right, .. }
            | Operation::ShiftRight { left, right, .. } => {
                if operand == 0 {
                    left
                } else {
                    right
                }
            }
            _ => return None,
        };
        match index {
            RCIndex::Register(reg) => self.register_name(ctx, reg),
            RCIndex::Constant(c) => Some(Name {
                kind: "constant",
                name: self.string_constant(c.0 as usize)?,
            }),
        }
    }

    /// The name of the function that is called by the current opcode.
    fn called_name(&self, ctx: Context<'gc>) -> Option<Name<'gc>> {
        match self.operation(self.opcode)? {
            Operation::Call { func, .. } | Operation::TailCall { func, .. } => {
                self.register_name(ctx, func)
            }
            _ => None,
        }
    }
}

fn changes_register(operation: Operation, reg: usize) -> bool {
    match operation {
        Operation::Move { dest, .. }
        | Operation::LoadConstant { dest, .. }
        | Operation::LoadBool { dest, .. }
        | Operation::NewTable { dest, .. }
        | Operation::GetTable { dest, .. }
        | Operation::GetUpTable { dest, .. }
        | Operation::TestSet { dest, .. }
        | Operation::Closure { dest, .. }
        | Operation::Concat { dest, .. }
        | Operation::GetUpValue { dest, .. }
        | Operation::Length { dest, .. }
        | Operation::Not { dest, .. }
        | Operation::Minus { dest, .. }
        | Operation::BitNot { dest, .. }
        | Operation::Add { dest, .. }
        | Operation::Sub { dest, .. }
        | Operation::Mul { dest, .. }
        | Operation::Div { dest, .. }
        | Operation::IDiv { dest, .. }
        | Operation::Mod { dest, .. }
        | Operation::Pow { dest, .. }
        | Operation::BitAnd { dest, .. }
        | Operation::BitOr { dest, .. }
        | Operation::BitXor { dest, .. }
        | Operation::ShiftLeft { dest, .. }
        | Operation::ShiftRight { dest, .. } => reg == dest.0 as usize,
        Operation::LoadNil { dest, count } => {
            (dest.0 as usize..dest.0 as usize + count as usize).contains(&reg)
        }
        Operation::VarArgs { dest, count } => {
            let count = count.to_constant().map_or(usize::MAX, |c| c as usize);
            (dest.0 as usize..(dest.0 as usize).saturating_add(count)).contains(&reg)
        }
        Operation::Call { func, .. } => reg >= func.0 as usize,
        Operation::SetList { base, .. } => reg > base.0 as usize,
        Operation::Method { base, .. } => reg == base.0 as usize || reg == base.0 as usize + 1,
        Operation::NumericForPrep { base, .. } | Operation::NumericForLoop { base, .. } => {
            (base.0 as usize..base.0 as usize + 4).contains(&reg)
        }
        Operation::GenericForCall { base, .. } => reg >= base.0 as usize + 4,
        Operation::GenericForLoop { base, .. } => reg == base.0 as usize,
        Operation::SetTable { .. }
        | Operation::SetUpTable { .. }
        | Operation::TailCall { .. }
        | Operation::Return { .. }
        | Operation::Jump { .. }
        | Operation::MarkClose { .. }
        | Operation::Test { .. }
        | Operation::SetUpValue { .. }
        | Operation::Eq { .. }
        | Operation::Less { .. }
        | Operation::LessEq { .. } => false,
    }
}

/// An empty string if there is no value.
struct Optional<T>(Option<T>);

impl<T: fmt::Display> fmt::Display for Optional<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Some(value) => value.fmt(f),
            None => Ok(()),
        }
    }
}

/// Create an error that contains a formatted string, without allocating temporary memory.
#[cold]
pub(crate) fn string_error<'gc>(ctx: Context<'gc>, message: fmt::Arguments<'_>) -> Error<'gc> {
    let mut len = ByteCounter(0);
    let _ = fmt::write(&mut len, message);
    match ctx.try_build_string(len.0, |buffer| {
        let _ = fmt::write(&mut ByteWriter(buffer), message);
    }) {
        Ok(s) => Error::Lua(LuaError(Value::String(s))),
        Err(_) => ctx.memory_error(),
    }
}

/// Create the error for the current opcode of a Lua function.
#[cold]
pub(super) fn vm_error<'gc>(
    ctx: Context<'gc>,
    frame: Option<&Frame<'gc>>,
    err: VMError,
) -> Error<'gc> {
    let position = Position::new(frame);
    let operand = match &err {
        VMError::OperatorError(err) => err.operand(),
        VMError::BadCall(_) => Some(0),
        _ => None,
    };
    let name = operand.and_then(|operand| position?.operand_name(ctx, operand));
    let is_iterator = matches!(err, VMError::BadCall(_))
        && position.is_some_and(|p| {
            matches!(
                p.operation(p.opcode),
                Some(Operation::GenericForCall { .. })
            )
        });

    if let VMError::NotClosable(constant) = err {
        let name = position.and_then(|p| p.string_constant(constant as usize));
        return string_error(
            ctx,
            format_args!(
                "{}variable '{}' got a non-closable value",
                Optional(position),
                Optional(name.map(display_utf8_lossy))
            ),
        );
    }

    let position = Optional(position);
    if let VMError::OperatorError(MetaOperatorError::NoInteger(_)) = err {
        let name = Optional(name);
        string_error(
            ctx,
            format_args!("{position}number{name} has no integer representation"),
        )
    } else if is_iterator {
        string_error(
            ctx,
            format_args!("{position}{err} (for iterator 'for iterator')"),
        )
    } else {
        string_error(ctx, format_args!("{position}{err}{}", Optional(name)))
    }
}

/// Convert the errors that are created by this crate into a string, which starts with the position from
/// where the callback has been called. All other Rust errors are kept as they are.
#[cold]
pub(super) fn callback_error<'gc>(
    ctx: Context<'gc>,
    caller: Option<&Frame<'gc>>,
    err: Error<'gc>,
) -> Error<'gc> {
    let Error::Runtime(runtime) = &err else {
        return err;
    };
    if runtime.is_out_of_memory() {
        return err;
    }

    let position = Position::new(caller);
    if let Some(type_error) = runtime.downcast::<TypeError>() {
        if type_error.argument == 0 {
            return string_error(ctx, format_args!("{}{type_error}", Optional(position)));
        }

        let name = position.and_then(|p| p.called_name(ctx));
        let mut argument = type_error.argument;
        if name.is_some_and(|n| n.kind == "method") {
            // The first argument is the object, which is not a part of the argument list.
            argument -= 1;
        }
        let position = Optional(position);
        return match name {
            Some(name) if argument == 0 => string_error(
                ctx,
                format_args!(
                    "{position}calling '{}' on bad self ({type_error})",
                    display_utf8_lossy(name.name)
                ),
            ),
            Some(name) => string_error(
                ctx,
                format_args!(
                    "{position}bad argument #{argument} to '{}' ({type_error})",
                    display_utf8_lossy(name.name)
                ),
            ),
            None => string_error(
                ctx,
                format_args!("{position}bad argument #{argument} to '?' ({type_error})"),
            ),
        };
    }

    macro_rules! convert {
        ($($ty:ty),*) => {
            $(
                if let Some(err) = runtime.downcast::<$ty>() {
                    return string_error(ctx, format_args!("{}{err}", Optional(position)));
                }
            )*
        };
    }
    convert!(
        ErrorMessage,
        MetaOperatorError,
        MetaCallError,
        TableError,
        InvalidTableKey,
        BadThreadMode,
        BadUserDataType
    );
    err
}

/// Add the position of a Lua function to an error, if it is a string.
#[cold]
pub(super) fn add_position<'gc>(
    ctx: Context<'gc>,
    frame: Option<&Frame<'gc>>,
    err: Value<'gc>,
) -> Error<'gc> {
    match (err, Position::new(frame)) {
        (Value::String(message), Some(position)) => {
            let prefix_len = {
                let mut len = ByteCounter(0);
                let _ = fmt::write(&mut len, format_args!("{position}"));
                len.0
            };
            match ctx.try_build_string(prefix_len + message.as_bytes().len(), |buffer| {
                let mut writer = ByteWriter(buffer);
                let _ = fmt::write(&mut writer, format_args!("{position}"));
                // Error messages may contain arbitrary bytes.
                writer.write_bytes(message.as_bytes());
            }) {
                Ok(s) => Error::Lua(LuaError(Value::String(s))),
                Err(_) => ctx.memory_error(),
            }
        }
        _ => Error::Lua(LuaError(err)),
    }
}
