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

/// The value of the lowest byte of an [`OpCode`] for every type of operation, which can be used as a pattern.
///
/// These are not ranges, because the compiler would then need two jumps to get to the code of an operation.
macro_rules! tag {
    // Only those where the key is a register or a constant. Arithmetic operations and comparisons are not separated
    // in the same way, this makes the VM slower because the compiler needs more registers for it.
    (GetTable, register) => {
        0x20
    };
    (GetTable, constant) => {
        0x22
    };
    (SetTable, register) => {
        0x2c | 0x2e
    };
    (SetTable, constant) => {
        0x2d | 0x2f
    };
    (Move) => {
        0x00
    };
    (MarkClose) => {
        0x19
    };
    (LoadConstant) => {
        0x01
    };
    (LoadBool) => {
        0x02
    };
    (LoadNil) => {
        0x03
    };
    (NewTable) => {
        0x04
    };
    (SetList) => {
        0x05
    };
    (Call) => {
        0x06
    };
    (TailCall) => {
        0x07
    };
    (Return) => {
        0x08
    };
    (VarArgs) => {
        0x09
    };
    (Jump) => {
        0x0a
    };
    (Test) => {
        0x0b
    };
    (TestSet) => {
        0x0c
    };
    (Closure) => {
        0x0d
    };
    (NumericForPrep) => {
        0x0e
    };
    (NumericForLoop) => {
        0x0f
    };
    (GenericForCall) => {
        0x10
    };
    (GenericForLoop) => {
        0x11
    };
    (Concat) => {
        0x12
    };
    (GetUpValue) => {
        0x13
    };
    (SetUpValue) => {
        0x14
    };
    (Length) => {
        0x15
    };
    (Not) => {
        0x16
    };
    (Minus) => {
        0x17
    };
    (BitNot) => {
        0x18
    };
    (GetTable) => {
        0x20 | 0x22
    };
    (GetUpTable) => {
        0x24 | 0x26
    };
    (Method) => {
        0x28 | 0x2a
    };
    (SetTable) => {
        0x2c | 0x2d | 0x2e | 0x2f
    };
    (SetUpTable) => {
        0x30 | 0x31 | 0x32 | 0x33
    };
    (Eq) => {
        0x34 | 0x35 | 0x36 | 0x37
    };
    (Less) => {
        0x38 | 0x39 | 0x3a | 0x3b
    };
    (LessEq) => {
        0x3c | 0x3d | 0x3e | 0x3f
    };
    (Add) => {
        0x40 | 0x41 | 0x42 | 0x43
    };
    (Sub) => {
        0x44 | 0x45 | 0x46 | 0x47
    };
    (Mul) => {
        0x48 | 0x49 | 0x4a | 0x4b
    };
    (Div) => {
        0x4c | 0x4d | 0x4e | 0x4f
    };
    (IDiv) => {
        0x50 | 0x51 | 0x52 | 0x53
    };
    (Mod) => {
        0x54 | 0x55 | 0x56 | 0x57
    };
    (Pow) => {
        0x58 | 0x59 | 0x5a | 0x5b
    };
    (BitAnd) => {
        0x5c | 0x5d | 0x5e | 0x5f
    };
    (BitOr) => {
        0x60 | 0x61 | 0x62 | 0x63
    };
    (BitXor) => {
        0x64 | 0x65 | 0x66 | 0x67
    };
    (ShiftLeft) => {
        0x68 | 0x69 | 0x6a | 0x6b
    };
    (ShiftRight) => {
        0x6c | 0x6d | 0x6e | 0x6f
    };
}

/// Convert an [`OpCode`] that is known to have a certain type into an [`Operation`].
macro_rules! operation {
    (Move, $raw:expr) => {
        $crate::opcode::Operation::Move {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            source: $crate::types::RegisterIndex($raw.operands().b),
        }
    };
    (MarkClose, $raw:expr) => {
        $crate::opcode::Operation::MarkClose {
            value: $crate::types::RegisterIndex($raw.operands().a),
            name: $crate::types::ConstantIndex16($raw.wide_operand()),
        }
    };
    (LoadConstant, $raw:expr) => {
        $crate::opcode::Operation::LoadConstant {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            constant: $crate::types::ConstantIndex16($raw.wide_operand()),
        }
    };
    (LoadBool, $raw:expr) => {
        $crate::opcode::Operation::LoadBool {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            value: $raw.operands().b != 0,
            skip_next: $raw.operands().c != 0,
        }
    };
    (LoadNil, $raw:expr) => {
        $crate::opcode::Operation::LoadNil {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            count: $raw.operands().b,
        }
    };
    (NewTable, $raw:expr) => {
        $crate::opcode::Operation::NewTable {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            array_size: $raw.operands().b,
            map_size: $raw.operands().c,
        }
    };
    (SetList, $raw:expr) => {
        $crate::opcode::Operation::SetList {
            base: $crate::types::RegisterIndex($raw.operands().a),
            count: $crate::types::VarCount::from_u8($raw.operands().b),
        }
    };
    (Call, $raw:expr) => {
        $crate::opcode::Operation::Call {
            func: $crate::types::RegisterIndex($raw.operands().a),
            args: $crate::types::VarCount::from_u8($raw.operands().b),
            returns: $crate::types::VarCount::from_u8($raw.operands().c),
        }
    };
    (TailCall, $raw:expr) => {
        $crate::opcode::Operation::TailCall {
            func: $crate::types::RegisterIndex($raw.operands().a),
            args: $crate::types::VarCount::from_u8($raw.operands().b),
        }
    };
    (Return, $raw:expr) => {
        $crate::opcode::Operation::Return {
            start: $crate::types::RegisterIndex($raw.operands().a),
            count: $crate::types::VarCount::from_u8($raw.operands().b),
        }
    };
    (VarArgs, $raw:expr) => {
        $crate::opcode::Operation::VarArgs {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            count: $crate::types::VarCount::from_u8($raw.operands().b),
        }
    };
    (Jump, $raw:expr) => {
        $crate::opcode::Operation::Jump {
            close_upvalues: $crate::types::Opt254::from_raw($raw.operands().a),
            offset: $raw.wide_operand() as i16,
        }
    };
    (Test, $raw:expr) => {
        $crate::opcode::Operation::Test {
            value: $crate::types::RegisterIndex($raw.operands().a),
            is_true: $raw.operands().b != 0,
        }
    };
    (TestSet, $raw:expr) => {
        $crate::opcode::Operation::TestSet {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            value: $crate::types::RegisterIndex($raw.operands().b),
            is_true: $raw.operands().c != 0,
        }
    };
    (Closure, $raw:expr) => {
        $crate::opcode::Operation::Closure {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            proto: $crate::types::PrototypeIndex($raw.operands().b),
        }
    };
    (NumericForPrep, $raw:expr) => {
        $crate::opcode::Operation::NumericForPrep {
            base: $crate::types::RegisterIndex($raw.operands().a),
            jump: $raw.wide_operand() as i16,
        }
    };
    (NumericForLoop, $raw:expr) => {
        $crate::opcode::Operation::NumericForLoop {
            base: $crate::types::RegisterIndex($raw.operands().a),
            jump: $raw.wide_operand() as i16,
        }
    };
    (GenericForCall, $raw:expr) => {
        $crate::opcode::Operation::GenericForCall {
            base: $crate::types::RegisterIndex($raw.operands().a),
            var_count: $raw.operands().b,
        }
    };
    (GenericForLoop, $raw:expr) => {
        $crate::opcode::Operation::GenericForLoop {
            base: $crate::types::RegisterIndex($raw.operands().a),
            jump: $raw.wide_operand() as i16,
        }
    };
    (Concat, $raw:expr) => {
        $crate::opcode::Operation::Concat {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            source: $crate::types::RegisterIndex($raw.operands().b),
            count: $raw.operands().c,
        }
    };
    (GetUpValue, $raw:expr) => {
        $crate::opcode::Operation::GetUpValue {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            source: $crate::types::UpValueIndex($raw.operands().b),
        }
    };
    (SetUpValue, $raw:expr) => {
        $crate::opcode::Operation::SetUpValue {
            dest: $crate::types::UpValueIndex($raw.operands().a),
            source: $crate::types::RegisterIndex($raw.operands().b),
        }
    };
    (Length, $raw:expr) => {
        $crate::opcode::Operation::Length {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            source: $crate::types::RegisterIndex($raw.operands().b),
        }
    };
    (Not, $raw:expr) => {
        $crate::opcode::Operation::Not {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            source: $crate::types::RegisterIndex($raw.operands().b),
        }
    };
    (Minus, $raw:expr) => {
        $crate::opcode::Operation::Minus {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            source: $crate::types::RegisterIndex($raw.operands().b),
        }
    };
    (BitNot, $raw:expr) => {
        $crate::opcode::Operation::BitNot {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            source: $crate::types::RegisterIndex($raw.operands().b),
        }
    };
    (GetTable, $raw:expr) => {
        $crate::opcode::Operation::GetTable {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            table: $crate::types::RegisterIndex($raw.operands().b),
            key: $raw.rc(2, $raw.operands().c),
        }
    };
    (GetUpTable, $raw:expr) => {
        $crate::opcode::Operation::GetUpTable {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            table: $crate::types::UpValueIndex($raw.operands().b),
            key: $raw.rc(2, $raw.operands().c),
        }
    };
    (Method, $raw:expr) => {
        $crate::opcode::Operation::Method {
            base: $crate::types::RegisterIndex($raw.operands().a),
            table: $crate::types::RegisterIndex($raw.operands().b),
            key: $raw.rc(2, $raw.operands().c),
        }
    };
    (SetTable, $raw:expr) => {
        $crate::opcode::Operation::SetTable {
            table: $crate::types::RegisterIndex($raw.operands().a),
            key: $raw.rc(1, $raw.operands().b),
            value: $raw.rc(2, $raw.operands().c),
        }
    };
    (SetUpTable, $raw:expr) => {
        $crate::opcode::Operation::SetUpTable {
            table: $crate::types::UpValueIndex($raw.operands().a),
            key: $raw.rc(1, $raw.operands().b),
            value: $raw.rc(2, $raw.operands().c),
        }
    };
    (Eq, $raw:expr) => {
        $crate::opcode::Operation::Eq {
            skip_if: $raw.operands().a != 0,
            left: $raw.rc(1, $raw.operands().b),
            right: $raw.rc(2, $raw.operands().c),
        }
    };
    (Less, $raw:expr) => {
        $crate::opcode::Operation::Less {
            skip_if: $raw.operands().a != 0,
            left: $raw.rc(1, $raw.operands().b),
            right: $raw.rc(2, $raw.operands().c),
        }
    };
    (LessEq, $raw:expr) => {
        $crate::opcode::Operation::LessEq {
            skip_if: $raw.operands().a != 0,
            left: $raw.rc(1, $raw.operands().b),
            right: $raw.rc(2, $raw.operands().c),
        }
    };
    (Add, $raw:expr) => {
        $crate::opcode::Operation::Add {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            left: $raw.rc(1, $raw.operands().b),
            right: $raw.rc(2, $raw.operands().c),
        }
    };
    (Sub, $raw:expr) => {
        $crate::opcode::Operation::Sub {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            left: $raw.rc(1, $raw.operands().b),
            right: $raw.rc(2, $raw.operands().c),
        }
    };
    (Mul, $raw:expr) => {
        $crate::opcode::Operation::Mul {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            left: $raw.rc(1, $raw.operands().b),
            right: $raw.rc(2, $raw.operands().c),
        }
    };
    (Div, $raw:expr) => {
        $crate::opcode::Operation::Div {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            left: $raw.rc(1, $raw.operands().b),
            right: $raw.rc(2, $raw.operands().c),
        }
    };
    (IDiv, $raw:expr) => {
        $crate::opcode::Operation::IDiv {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            left: $raw.rc(1, $raw.operands().b),
            right: $raw.rc(2, $raw.operands().c),
        }
    };
    (Mod, $raw:expr) => {
        $crate::opcode::Operation::Mod {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            left: $raw.rc(1, $raw.operands().b),
            right: $raw.rc(2, $raw.operands().c),
        }
    };
    (Pow, $raw:expr) => {
        $crate::opcode::Operation::Pow {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            left: $raw.rc(1, $raw.operands().b),
            right: $raw.rc(2, $raw.operands().c),
        }
    };
    (BitAnd, $raw:expr) => {
        $crate::opcode::Operation::BitAnd {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            left: $raw.rc(1, $raw.operands().b),
            right: $raw.rc(2, $raw.operands().c),
        }
    };
    (BitOr, $raw:expr) => {
        $crate::opcode::Operation::BitOr {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            left: $raw.rc(1, $raw.operands().b),
            right: $raw.rc(2, $raw.operands().c),
        }
    };
    (BitXor, $raw:expr) => {
        $crate::opcode::Operation::BitXor {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            left: $raw.rc(1, $raw.operands().b),
            right: $raw.rc(2, $raw.operands().c),
        }
    };
    (ShiftLeft, $raw:expr) => {
        $crate::opcode::Operation::ShiftLeft {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            left: $raw.rc(1, $raw.operands().b),
            right: $raw.rc(2, $raw.operands().c),
        }
    };
    (ShiftRight, $raw:expr) => {
        $crate::opcode::Operation::ShiftRight {
            dest: $crate::types::RegisterIndex($raw.operands().a),
            left: $raw.rc(1, $raw.operands().b),
            right: $raw.rc(2, $raw.operands().c),
        }
    };
}

pub(crate) use {operation, tag};

#[derive(Copy, Clone)]
pub(crate) struct Operands {
    pub a: u8,
    pub b: u8,
    pub c: u8,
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
    #[inline(always)]
    pub fn decode(self) -> Operation {
        match self.try_decode() {
            Some(operation) => operation,
            None => panic!("invalid opcode"),
        }
    }

    #[inline(always)]
    pub fn try_decode(self) -> Option<Operation> {
        Some(match self.tag() {
            tag!(Move) => operation!(Move, self),
            tag!(MarkClose) => operation!(MarkClose, self),
            tag!(LoadConstant) => operation!(LoadConstant, self),
            tag!(LoadBool) => operation!(LoadBool, self),
            tag!(LoadNil) => operation!(LoadNil, self),
            tag!(NewTable) => operation!(NewTable, self),
            tag!(SetList) => operation!(SetList, self),
            tag!(Call) => operation!(Call, self),
            tag!(TailCall) => operation!(TailCall, self),
            tag!(Return) => operation!(Return, self),
            tag!(VarArgs) => operation!(VarArgs, self),
            tag!(Jump) => operation!(Jump, self),
            tag!(Test) => operation!(Test, self),
            tag!(TestSet) => operation!(TestSet, self),
            tag!(Closure) => operation!(Closure, self),
            tag!(NumericForPrep) => operation!(NumericForPrep, self),
            tag!(NumericForLoop) => operation!(NumericForLoop, self),
            tag!(GenericForCall) => operation!(GenericForCall, self),
            tag!(GenericForLoop) => operation!(GenericForLoop, self),
            tag!(Concat) => operation!(Concat, self),
            tag!(GetUpValue) => operation!(GetUpValue, self),
            tag!(SetUpValue) => operation!(SetUpValue, self),
            tag!(Length) => operation!(Length, self),
            tag!(Not) => operation!(Not, self),
            tag!(Minus) => operation!(Minus, self),
            tag!(BitNot) => operation!(BitNot, self),
            tag!(GetTable) => operation!(GetTable, self),
            tag!(GetUpTable) => operation!(GetUpTable, self),
            tag!(Method) => operation!(Method, self),
            tag!(SetTable) => operation!(SetTable, self),
            tag!(SetUpTable) => operation!(SetUpTable, self),
            tag!(Eq) => operation!(Eq, self),
            tag!(Less) => operation!(Less, self),
            tag!(LessEq) => operation!(LessEq, self),
            tag!(Add) => operation!(Add, self),
            tag!(Sub) => operation!(Sub, self),
            tag!(Mul) => operation!(Mul, self),
            tag!(Div) => operation!(Div, self),
            tag!(IDiv) => operation!(IDiv, self),
            tag!(Mod) => operation!(Mod, self),
            tag!(Pow) => operation!(Pow, self),
            tag!(BitAnd) => operation!(BitAnd, self),
            tag!(BitOr) => operation!(BitOr, self),
            tag!(BitXor) => operation!(BitXor, self),
            tag!(ShiftLeft) => operation!(ShiftLeft, self),
            tag!(ShiftRight) => operation!(ShiftRight, self),
            _ => return None,
        })
    }

    /// The offset of a [`Operation::Jump`] that does not close any upvalues.
    #[inline(always)]
    pub(crate) fn simple_jump(self) -> Option<i16> {
        const SIMPLE_JUMP: u16 = 0xff00 | tag!(Jump);
        (self.0 as u16 == SIMPLE_JUMP).then_some(self.wide_operand() as i16)
    }

    #[inline(always)]
    pub(crate) fn tag(self) -> u8 {
        self.0 as u8
    }

    #[inline(always)]
    pub(crate) fn operands(self) -> Operands {
        let [_, a, b, c] = self.0.to_le_bytes();
        Operands { a, b, c }
    }

    /// The last two operands as a single one.
    #[inline(always)]
    pub(crate) fn wide_operand(self) -> u16 {
        (self.0 >> 16) as u16
    }

    #[inline(always)]
    pub(crate) fn rc(self, operand: u8, index: u8) -> RCIndex {
        if self.0 & (1 << (operand - 1)) != 0 {
            RCIndex::Constant(ConstantIndex8(index))
        } else {
            RCIndex::Register(RegisterIndex(index))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_jump() {
        let jump = |offset, close_upvalues| {
            OpCode::encode(Operation::Jump {
                offset,
                close_upvalues,
            })
            .simple_jump()
        };
        for offset in [0, 1, -1, 300, i16::MIN, i16::MAX] {
            assert_eq!(jump(offset, Opt254::none()), Some(offset));
            assert_eq!(jump(offset, Opt254::try_some(0).unwrap()), None);
            assert_eq!(jump(offset, Opt254::try_some(254).unwrap()), None);
        }
        let other = Operation::Move {
            dest: RegisterIndex(255),
            source: RegisterIndex(0),
        };
        assert_eq!(OpCode::encode(other).simple_jump(), None);
    }
}
