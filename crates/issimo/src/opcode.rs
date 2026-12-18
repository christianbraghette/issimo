use core::fmt;

use issimo_gc::Collect;

use crate::types::{
    ConstantIndex16, ConstantIndex8, Opt254, PrototypeIndex, RegisterIndex, UpValueIndex, VarCount,
};

#[derive(Debug, Copy, Clone, Collect)]
#[collect(require_static)]
pub enum RCIndex {
    Register(RegisterIndex),
    Constant(ConstantIndex8),
}

impl From<RegisterIndex> for RCIndex {
    fn from(value: RegisterIndex) -> Self {
        Self::Register(value)
    }
}

impl From<ConstantIndex8> for RCIndex {
    fn from(value: ConstantIndex8) -> Self {
        Self::Constant(value)
    }
}

#[derive(Debug, Copy, Clone, Collect)]
#[collect(require_static)]
pub enum Operation {
    Move {
        dest: RegisterIndex,
        source: RegisterIndex,
    },
    LoadConstant {
        dest: RegisterIndex,
        constant: ConstantIndex16,
    },
    LoadBool {
        dest: RegisterIndex,
        value: bool,
        // If true, unconditionally skip the next instruction
        skip_next: bool,
    },
    // Load `count` Nil values starting at `dest`
    LoadNil {
        dest: RegisterIndex,
        count: u8,
    },
    NewTable {
        dest: RegisterIndex,
        array_size: u8,
        map_size: u8,
    },
    GetTable {
        dest: RegisterIndex,
        table: RegisterIndex,
        key: RCIndex,
    },
    SetTable {
        table: RegisterIndex,
        key: RCIndex,
        value: RCIndex,
    },
    GetUpTable {
        dest: RegisterIndex,
        table: UpValueIndex,
        key: RCIndex,
    },
    SetUpTable {
        table: UpValueIndex,
        key: RCIndex,
        value: RCIndex,
    },
    /// Set elements of a table as a list.
    ///
    /// Expects the table to be at the `base` index, and it expects a register for the last set
    /// table index at `base + 1`. The register at `base + 1` must *always* be an integer.
    ///
    /// On execution, it will set N values in the table from indexes `base + 1..base + 1 + n`,
    /// offset all of the indexes by the `base + 1` starting index, and increment the starting index
    /// by however many values were set.
    SetList {
        base: RegisterIndex,
        count: VarCount,
    },
    /// Call the given function with arguments placed after it, invalidates the function register
    /// and all registers above it. When the function returns, the results are placed starting where
    /// the function was located.
    Call {
        func: RegisterIndex,
        args: VarCount,
        returns: VarCount,
    },
    /// Effectively, call the given function with the arguments placed after it, and return the
    /// results of this function to the upper frame. Invalidates the entire current frame and
    /// replaces it with the called function.
    TailCall {
        func: RegisterIndex,
        args: VarCount,
    },
    Return {
        start: RegisterIndex,
        count: VarCount,
    },
    /// Places the contents of the "varargs" at the given register, expecting the given count.
    /// If the count is "variable", then the top of the stack indicates the number of available
    /// arguments.
    VarArgs {
        dest: RegisterIndex,
        count: VarCount,
    },
    Jump {
        offset: i16,
        // If set, close upvalues >= `close_upvalues`
        close_upvalues: Opt254,
    },
    /// Call the `__close` metamethod of the value in a register when the register goes out of scope. This
    /// is done by the same operations that close upvalues: `Jump` (if `close_upvalues` is set), and `Return`.
    ///
    /// Does nothing for `nil` and `false`, and fails if any other value does not have this metamethod. The
    /// name of the variable is only used for the error message.
    MarkClose {
        value: RegisterIndex,
        name: ConstantIndex16,
    },
    /// Test the register as a boolean, if its boolean value matches `is_true`, skip the next
    /// instruction.
    Test {
        value: RegisterIndex,
        is_true: bool,
    },
    /// Test the value at the `value` register as a boolean, if its boolean value matches `is_true`,
    /// skip the next instruction, otherwise assign the given value (not converted to a boolean) to
    /// the destination register.
    TestSet {
        dest: RegisterIndex,
        value: RegisterIndex,
        is_true: bool,
    },
    Closure {
        dest: RegisterIndex,
        proto: PrototypeIndex,
    },
    /// Used to set up for a numeric for loop:
    ///
    /// if R(base)..R(base + 1) has no iterations then
    ///     pc += jump
    /// else
    ///     R(base + 3) = R(base)
    /// end
    ///
    /// Either all values are converted to floats, or R(base) and R(base + 2) are integers. In this case
    /// R(base + 1) is replaced by the number of iterations after the first one.
    NumericForPrep {
        base: RegisterIndex,
        jump: i16,
    },
    /// Used to iterate a numeric for loop:
    ///
    /// if there is another iteration then
    ///     R(base) += R(base + 2)
    ///     R(base + 3) = R(base)
    ///     pc += jump
    /// end
    NumericForLoop {
        base: RegisterIndex,
        jump: i16,
    },
    /// Used to set up for a generic for loop:
    ///
    /// R(base + 4), ..., R(base + 3 + var_count) = R(base)(R(base + 1), R(base + 2))
    ///
    /// R(base + 3) contains a value that is closed at the end of the loop.
    GenericForCall {
        base: RegisterIndex,
        var_count: u8,
    },
    /// Used to iterate a generic for loop:
    ///
    /// if R(base + 2) ~= nil then
    ///     R(base) = R(base + 2)
    ///     pc += jump
    /// end
    GenericForLoop {
        base: RegisterIndex,
        jump: i16,
    },
    /// Used for calling methods on tables:
    /// R(base + 1) = R(table)
    /// R(base) = R(table)[RC(key)]
    Method {
        base: RegisterIndex,
        table: RegisterIndex,
        key: RCIndex,
    },
    /// Concatenate the given arguments into a string
    Concat {
        dest: RegisterIndex,
        source: RegisterIndex,
        count: u8,
    },
    GetUpValue {
        dest: RegisterIndex,
        source: UpValueIndex,
    },
    SetUpValue {
        dest: UpValueIndex,
        source: RegisterIndex,
    },
    Length {
        dest: RegisterIndex,
        source: RegisterIndex,
    },
    Eq {
        skip_if: bool,
        left: RCIndex,
        right: RCIndex,
    },
    Less {
        skip_if: bool,
        left: RCIndex,
        right: RCIndex,
    },
    LessEq {
        skip_if: bool,
        left: RCIndex,
        right: RCIndex,
    },
    Not {
        dest: RegisterIndex,
        source: RegisterIndex,
    },
    Minus {
        dest: RegisterIndex,
        source: RegisterIndex,
    },
    Add {
        dest: RegisterIndex,
        left: RCIndex,
        right: RCIndex,
    },
    Sub {
        dest: RegisterIndex,
        left: RCIndex,
        right: RCIndex,
    },
    Mul {
        dest: RegisterIndex,
        left: RCIndex,
        right: RCIndex,
    },
    Div {
        dest: RegisterIndex,
        left: RCIndex,
        right: RCIndex,
    },
    IDiv {
        dest: RegisterIndex,
        left: RCIndex,
        right: RCIndex,
    },
    Mod {
        dest: RegisterIndex,
        left: RCIndex,
        right: RCIndex,
    },
    Pow {
        dest: RegisterIndex,
        left: RCIndex,
        right: RCIndex,
    },
    BitAnd {
        dest: RegisterIndex,
        left: RCIndex,
        right: RCIndex,
    },
    BitOr {
        dest: RegisterIndex,
        left: RCIndex,
        right: RCIndex,
    },
    BitXor {
        dest: RegisterIndex,
        left: RCIndex,
        right: RCIndex,
    },
    ShiftLeft {
        dest: RegisterIndex,
        left: RCIndex,
        right: RCIndex,
    },
    ShiftRight {
        dest: RegisterIndex,
        left: RCIndex,
        right: RCIndex,
    },
    BitNot {
        dest: RegisterIndex,
        source: RegisterIndex,
    },
}

/// An [`Operation`] encoded as 32 bits.
///
/// From the lowest to the highest byte, this contains a tag for the type of operation and up to three
/// operands. Some operations have a single 16 bit operand instead of the last two. For operands that are
/// an [`RCIndex`], the two lowest bits of the tag contain whether the second or third operand is a
/// constant.
///
/// This is a part of the [bytecode format](crate::bytecode), so [`crate::bytecode::VERSION`] must be
/// changed whenever this is.
#[derive(Copy, Clone, Eq, PartialEq, Collect)]
#[collect(require_static)]
#[repr(transparent)]
pub struct OpCode(u32);

impl fmt::Debug for OpCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.try_decode() {
            Some(operation) => operation.fmt(f),
            None => write!(f, "OpCode({:#010x})", self.0),
        }
    }
}

impl OpCode {
    /// This may not contain a valid operation, which must be checked with [`OpCode::try_decode`].
    pub fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    pub fn into_raw(self) -> u32 {
        self.0
    }

    pub fn encode(operation: Operation) -> Self {
        fn pack(tag: u8, a: u8, b: u8, c: u8) -> u32 {
            u32::from_le_bytes([tag, a, b, c])
        }

        fn wide(tag: u8, a: u8, bc: u16) -> u32 {
            (bc as u32) << 16 | pack(tag, a, 0, 0)
        }

        fn rc_flag(operand: u8, index: RCIndex) -> u8 {
            (matches!(index, RCIndex::Constant(_)) as u8) << (operand - 1)
        }

        fn rc_index(index: RCIndex) -> u8 {
            match index {
                RCIndex::Register(i) => i.0,
                RCIndex::Constant(i) => i.0,
            }
        }

        Self(match operation {
            Operation::Move { dest, source } => pack(0x00, dest.0, source.0, 0),
            Operation::LoadConstant { dest, constant } => wide(0x01, dest.0, constant.0),
            Operation::LoadBool {
                dest,
                value,
                skip_next,
            } => pack(0x02, dest.0, value as u8, skip_next as u8),
            Operation::LoadNil { dest, count } => pack(0x03, dest.0, count, 0),
            Operation::NewTable {
                dest,
                array_size,
                map_size,
            } => pack(0x04, dest.0, array_size, map_size),
            Operation::SetList { base, count } => pack(0x05, base.0, count.into_u8(), 0),
            Operation::Call {
                func,
                args,
                returns,
            } => pack(0x06, func.0, args.into_u8(), returns.into_u8()),
            Operation::TailCall { func, args } => pack(0x07, func.0, args.into_u8(), 0),
            Operation::Return { start, count } => pack(0x08, start.0, count.into_u8(), 0),
            Operation::VarArgs { dest, count } => pack(0x09, dest.0, count.into_u8(), 0),
            Operation::Jump {
                close_upvalues,
                offset,
            } => wide(0x0a, close_upvalues.into_raw(), offset as u16),
            Operation::Test { value, is_true } => pack(0x0b, value.0, is_true as u8, 0),
            Operation::TestSet {
                dest,
                value,
                is_true,
            } => pack(0x0c, dest.0, value.0, is_true as u8),
            Operation::Closure { dest, proto } => pack(0x0d, dest.0, proto.0, 0),
            Operation::NumericForPrep { base, jump } => wide(0x0e, base.0, jump as u16),
            Operation::NumericForLoop { base, jump } => wide(0x0f, base.0, jump as u16),
            Operation::GenericForCall { base, var_count } => pack(0x10, base.0, var_count, 0),
            Operation::GenericForLoop { base, jump } => wide(0x11, base.0, jump as u16),
            Operation::Concat {
                dest,
                source,
                count,
            } => pack(0x12, dest.0, source.0, count),
            Operation::GetUpValue { dest, source } => pack(0x13, dest.0, source.0, 0),
            Operation::SetUpValue { dest, source } => pack(0x14, dest.0, source.0, 0),
            Operation::Length { dest, source } => pack(0x15, dest.0, source.0, 0),
            Operation::Not { dest, source } => pack(0x16, dest.0, source.0, 0),
            Operation::Minus { dest, source } => pack(0x17, dest.0, source.0, 0),
            Operation::BitNot { dest, source } => pack(0x18, dest.0, source.0, 0),
            Operation::GetTable { dest, table, key } => {
                pack(0x20 | rc_flag(2, key), dest.0, table.0, rc_index(key))
            }
            Operation::GetUpTable { dest, table, key } => {
                pack(0x24 | rc_flag(2, key), dest.0, table.0, rc_index(key))
            }
            Operation::MarkClose { value, name } => wide(0x19, value.0, name.0),
            Operation::Method { base, table, key } => {
                pack(0x28 | rc_flag(2, key), base.0, table.0, rc_index(key))
            }
            Operation::SetTable { table, key, value } => pack(
                0x2c | rc_flag(1, key) | rc_flag(2, value),
                table.0,
                rc_index(key),
                rc_index(value),
            ),
            Operation::SetUpTable { table, key, value } => pack(
                0x30 | rc_flag(1, key) | rc_flag(2, value),
                table.0,
                rc_index(key),
                rc_index(value),
            ),
            Operation::Eq {
                skip_if,
                left,
                right,
            } => pack(
                0x34 | rc_flag(1, left) | rc_flag(2, right),
                skip_if as u8,
                rc_index(left),
                rc_index(right),
            ),
            Operation::Less {
                skip_if,
                left,
                right,
            } => pack(
                0x38 | rc_flag(1, left) | rc_flag(2, right),
                skip_if as u8,
                rc_index(left),
                rc_index(right),
            ),
            Operation::LessEq {
                skip_if,
                left,
                right,
            } => pack(
                0x3c | rc_flag(1, left) | rc_flag(2, right),
                skip_if as u8,
                rc_index(left),
                rc_index(right),
            ),
            Operation::Add { dest, left, right } => pack(
                0x40 | rc_flag(1, left) | rc_flag(2, right),
                dest.0,
                rc_index(left),
                rc_index(right),
            ),
            Operation::Sub { dest, left, right } => pack(
                0x44 | rc_flag(1, left) | rc_flag(2, right),
                dest.0,
                rc_index(left),
                rc_index(right),
            ),
            Operation::Mul { dest, left, right } => pack(
                0x48 | rc_flag(1, left) | rc_flag(2, right),
                dest.0,
                rc_index(left),
                rc_index(right),
            ),
            Operation::Div { dest, left, right } => pack(
                0x4c | rc_flag(1, left) | rc_flag(2, right),
                dest.0,
                rc_index(left),
                rc_index(right),
            ),
            Operation::IDiv { dest, left, right } => pack(
                0x50 | rc_flag(1, left) | rc_flag(2, right),
                dest.0,
                rc_index(left),
                rc_index(right),
            ),
            Operation::Mod { dest, left, right } => pack(
                0x54 | rc_flag(1, left) | rc_flag(2, right),
                dest.0,
                rc_index(left),
                rc_index(right),
            ),
            Operation::Pow { dest, left, right } => pack(
                0x58 | rc_flag(1, left) | rc_flag(2, right),
                dest.0,
                rc_index(left),
                rc_index(right),
            ),
            Operation::BitAnd { dest, left, right } => pack(
                0x5c | rc_flag(1, left) | rc_flag(2, right),
                dest.0,
                rc_index(left),
                rc_index(right),
            ),
            Operation::BitOr { dest, left, right } => pack(
                0x60 | rc_flag(1, left) | rc_flag(2, right),
                dest.0,
                rc_index(left),
                rc_index(right),
            ),
            Operation::BitXor { dest, left, right } => pack(
                0x64 | rc_flag(1, left) | rc_flag(2, right),
                dest.0,
                rc_index(left),
                rc_index(right),
            ),
            Operation::ShiftLeft { dest, left, right } => pack(
                0x68 | rc_flag(1, left) | rc_flag(2, right),
                dest.0,
                rc_index(left),
                rc_index(right),
            ),
            Operation::ShiftRight { dest, left, right } => pack(
                0x6c | rc_flag(1, left) | rc_flag(2, right),
                dest.0,
                rc_index(left),
                rc_index(right),
            ),
        })
    }

    /// # Panics
    ///
    /// Panics if this is not a valid operation.
    #[inline]
    pub fn decode(self) -> Operation {
        match self.try_decode() {
            Some(operation) => operation,
            None => panic!("invalid opcode"),
        }
    }

    #[inline]
    pub fn try_decode(self) -> Option<Operation> {
        let [tag, a, b, c] = self.0.to_le_bytes();
        let bc = (self.0 >> 16) as u16;
        let rc = |operand: u8, index: u8| {
            if tag & (1 << (operand - 1)) != 0 {
                RCIndex::Constant(ConstantIndex8(index))
            } else {
                RCIndex::Register(RegisterIndex(index))
            }
        };

        Some(match tag {
            0x00 => Operation::Move {
                dest: RegisterIndex(a),
                source: RegisterIndex(b),
            },
            0x19 => Operation::MarkClose {
                value: RegisterIndex(a),
                name: ConstantIndex16(bc),
            },
            0x01 => Operation::LoadConstant {
                dest: RegisterIndex(a),
                constant: ConstantIndex16(bc),
            },
            0x02 => Operation::LoadBool {
                dest: RegisterIndex(a),
                value: b != 0,
                skip_next: c != 0,
            },
            0x03 => Operation::LoadNil {
                dest: RegisterIndex(a),
                count: b,
            },
            0x04 => Operation::NewTable {
                dest: RegisterIndex(a),
                array_size: b,
                map_size: c,
            },
            0x05 => Operation::SetList {
                base: RegisterIndex(a),
                count: VarCount::from_u8(b),
            },
            0x06 => Operation::Call {
                func: RegisterIndex(a),
                args: VarCount::from_u8(b),
                returns: VarCount::from_u8(c),
            },
            0x07 => Operation::TailCall {
                func: RegisterIndex(a),
                args: VarCount::from_u8(b),
            },
            0x08 => Operation::Return {
                start: RegisterIndex(a),
                count: VarCount::from_u8(b),
            },
            0x09 => Operation::VarArgs {
                dest: RegisterIndex(a),
                count: VarCount::from_u8(b),
            },
            0x0a => Operation::Jump {
                close_upvalues: Opt254::from_raw(a),
                offset: bc as i16,
            },
            0x0b => Operation::Test {
                value: RegisterIndex(a),
                is_true: b != 0,
            },
            0x0c => Operation::TestSet {
                dest: RegisterIndex(a),
                value: RegisterIndex(b),
                is_true: c != 0,
            },
            0x0d => Operation::Closure {
                dest: RegisterIndex(a),
                proto: PrototypeIndex(b),
            },
            0x0e => Operation::NumericForPrep {
                base: RegisterIndex(a),
                jump: bc as i16,
            },
            0x0f => Operation::NumericForLoop {
                base: RegisterIndex(a),
                jump: bc as i16,
            },
            0x10 => Operation::GenericForCall {
                base: RegisterIndex(a),
                var_count: b,
            },
            0x11 => Operation::GenericForLoop {
                base: RegisterIndex(a),
                jump: bc as i16,
            },
            0x12 => Operation::Concat {
                dest: RegisterIndex(a),
                source: RegisterIndex(b),
                count: c,
            },
            0x13 => Operation::GetUpValue {
                dest: RegisterIndex(a),
                source: UpValueIndex(b),
            },
            0x14 => Operation::SetUpValue {
                dest: UpValueIndex(a),
                source: RegisterIndex(b),
            },
            0x15 => Operation::Length {
                dest: RegisterIndex(a),
                source: RegisterIndex(b),
            },
            0x16 => Operation::Not {
                dest: RegisterIndex(a),
                source: RegisterIndex(b),
            },
            0x17 => Operation::Minus {
                dest: RegisterIndex(a),
                source: RegisterIndex(b),
            },
            0x18 => Operation::BitNot {
                dest: RegisterIndex(a),
                source: RegisterIndex(b),
            },
            0x20 | 0x22 => Operation::GetTable {
                dest: RegisterIndex(a),
                table: RegisterIndex(b),
                key: rc(2, c),
            },
            0x24 | 0x26 => Operation::GetUpTable {
                dest: RegisterIndex(a),
                table: UpValueIndex(b),
                key: rc(2, c),
            },
            0x28 | 0x2a => Operation::Method {
                base: RegisterIndex(a),
                table: RegisterIndex(b),
                key: rc(2, c),
            },
            0x2c..=0x2f => Operation::SetTable {
                table: RegisterIndex(a),
                key: rc(1, b),
                value: rc(2, c),
            },
            0x30..=0x33 => Operation::SetUpTable {
                table: UpValueIndex(a),
                key: rc(1, b),
                value: rc(2, c),
            },
            0x34..=0x37 => Operation::Eq {
                skip_if: a != 0,
                left: rc(1, b),
                right: rc(2, c),
            },
            0x38..=0x3b => Operation::Less {
                skip_if: a != 0,
                left: rc(1, b),
                right: rc(2, c),
            },
            0x3c..=0x3f => Operation::LessEq {
                skip_if: a != 0,
                left: rc(1, b),
                right: rc(2, c),
            },
            0x40..=0x43 => Operation::Add {
                dest: RegisterIndex(a),
                left: rc(1, b),
                right: rc(2, c),
            },
            0x44..=0x47 => Operation::Sub {
                dest: RegisterIndex(a),
                left: rc(1, b),
                right: rc(2, c),
            },
            0x48..=0x4b => Operation::Mul {
                dest: RegisterIndex(a),
                left: rc(1, b),
                right: rc(2, c),
            },
            0x4c..=0x4f => Operation::Div {
                dest: RegisterIndex(a),
                left: rc(1, b),
                right: rc(2, c),
            },
            0x50..=0x53 => Operation::IDiv {
                dest: RegisterIndex(a),
                left: rc(1, b),
                right: rc(2, c),
            },
            0x54..=0x57 => Operation::Mod {
                dest: RegisterIndex(a),
                left: rc(1, b),
                right: rc(2, c),
            },
            0x58..=0x5b => Operation::Pow {
                dest: RegisterIndex(a),
                left: rc(1, b),
                right: rc(2, c),
            },
            0x5c..=0x5f => Operation::BitAnd {
                dest: RegisterIndex(a),
                left: rc(1, b),
                right: rc(2, c),
            },
            0x60..=0x63 => Operation::BitOr {
                dest: RegisterIndex(a),
                left: rc(1, b),
                right: rc(2, c),
            },
            0x64..=0x67 => Operation::BitXor {
                dest: RegisterIndex(a),
                left: rc(1, b),
                right: rc(2, c),
            },
            0x68..=0x6b => Operation::ShiftLeft {
                dest: RegisterIndex(a),
                left: rc(1, b),
                right: rc(2, c),
            },
            0x6c..=0x6f => Operation::ShiftRight {
                dest: RegisterIndex(a),
                left: rc(1, b),
                right: rc(2, c),
            },
            _ => return None,
        })
    }
}
