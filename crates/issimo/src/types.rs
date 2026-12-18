use core::fmt::{self, Debug};

use issimo_gc::Collect;

/// An index that points to a register in the stack relative to the current frame.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Collect)]
#[collect(require_static)]
pub struct RegisterIndex(pub u8);

/// An 8 bit index into the constant table
#[derive(Debug, Copy, Clone, Eq, PartialEq, Collect)]
#[collect(require_static)]
pub struct ConstantIndex8(pub u8);

/// A 16 bit index into the constant table
#[derive(Debug, Copy, Clone, Eq, PartialEq, Collect)]
#[collect(require_static)]
pub struct ConstantIndex16(pub u16);

/// An index into the upvalue table
#[derive(Debug, Copy, Clone, Eq, PartialEq, Collect)]
#[collect(require_static)]
pub struct UpValueIndex(pub u8);

/// An index into the prototype table
#[derive(Debug, Copy, Clone, Eq, PartialEq, Collect)]
#[collect(require_static)]
pub struct PrototypeIndex(pub u8);

/// A one byte Option value that can either be Some(0-254) or None
#[derive(Copy, Clone, Eq, PartialEq, Collect)]
#[collect(require_static)]
pub struct Opt254(u8);

#[derive(Debug, Collect, Clone, Copy, PartialEq, Eq)]
#[collect(require_static)]
pub enum UpValueDescriptor {
    Environment,
    ParentLocal(RegisterIndex),
    Outer(UpValueIndex),
}

impl Opt254 {
    pub fn try_new(v: Option<u8>) -> Option<Opt254> {
        if let Some(v) = v {
            if v == 255 {
                None
            } else {
                Some(Opt254(v))
            }
        } else {
            Some(Opt254(255))
        }
    }

    pub fn new(v: Option<u8>) -> Opt254 {
        Opt254::try_new(v).expect("Opt254 cannot hold Some(255)")
    }

    pub fn some(v: u8) -> Opt254 {
        Opt254::new(Some(v))
    }

    pub fn try_some(v: u8) -> Option<Opt254> {
        Opt254::try_new(Some(v))
    }

    pub fn none() -> Opt254 {
        Opt254::new(None)
    }

    /// 255 is `None`, anything else is `Some`.
    pub fn from_raw(v: u8) -> Opt254 {
        Opt254(v)
    }

    pub fn into_raw(self) -> u8 {
        self.0
    }

    pub fn is_some(self) -> bool {
        self.to_u8().is_some()
    }

    pub fn is_none(self) -> bool {
        self.to_u8().is_none()
    }

    pub fn to_u8(self) -> Option<u8> {
        if self.0 == 255 {
            None
        } else {
            Some(self.0)
        }
    }
}

impl Debug for Opt254 {
    fn fmt(&self, fmt: &mut fmt::Formatter) -> fmt::Result {
        if self.0 == 255 {
            write!(fmt, "Opt254(None)")
        } else {
            write!(fmt, "Opt254(Some({}))", self.0)
        }
    }
}

/// Count of arguments or return values which can either be a constant between 0-254 or a special
/// "variable" value.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Collect)]
#[collect(require_static)]
pub struct VarCount(Opt254);

impl VarCount {
    pub fn variable() -> VarCount {
        VarCount(Opt254::none())
    }

    pub fn constant(constant: u8) -> VarCount {
        VarCount(Opt254::some(constant))
    }

    pub fn try_constant(constant: u8) -> Option<VarCount> {
        Opt254::try_some(constant).map(VarCount)
    }

    /// 255 is "variable", anything else is a constant.
    pub fn from_u8(v: u8) -> VarCount {
        VarCount(Opt254(v))
    }

    pub fn into_u8(self) -> u8 {
        self.0 .0
    }

    pub fn is_variable(self) -> bool {
        self.0.is_none()
    }

    pub fn to_constant(self) -> Option<u8> {
        self.0.to_u8()
    }
}

/// A 0-indexed line number of the current source input.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Collect)]
#[collect(require_static)]
#[repr(transparent)]
pub struct LineNumber(pub u32);

impl fmt::Display for LineNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", u128::from(self.0) + 1)
    }
}

/// The source line of an opcode and all of the following ones, up to the next `OpCodeLine`.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Collect)]
#[collect(require_static)]
#[repr(C)]
pub struct OpCodeLine {
    pub opcode: u32,
    pub line_number: LineNumber,
}

/// The name of a local variable, and the opcodes for which it is in the given register.
#[derive(Debug, Copy, Clone, Collect)]
#[collect(no_drop)]
pub struct LocalVariable<S> {
    pub name: S,
    pub register: RegisterIndex,
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, Copy, Clone, Collect)]
#[collect(no_drop)]
pub enum FunctionRef<S> {
    Named(S, LineNumber),
    Expression(LineNumber),
    Chunk,
}

impl<S: fmt::Display> fmt::Display for FunctionRef<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FunctionRef::Named(name, line) => write!(f, "<function '{name}' at line {line}>"),
            FunctionRef::Expression(line) => write!(f, "<function at line {line}>"),
            FunctionRef::Chunk => write!(f, "<chunk>"),
        }
    }
}

impl<S> FunctionRef<S> {
    pub fn as_string_ref(&self) -> FunctionRef<&S> {
        match self {
            Self::Named(name, ln) => FunctionRef::Named(name, *ln),
            Self::Expression(ln) => FunctionRef::Expression(*ln),
            Self::Chunk => FunctionRef::Chunk,
        }
    }

    pub fn map_strings<S2>(self, f: impl Fn(S) -> S2) -> FunctionRef<S2> {
        match self {
            Self::Named(name, ln) => FunctionRef::Named(f(name), ln),
            Self::Expression(ln) => FunctionRef::Expression(ln),
            Self::Chunk => FunctionRef::Chunk,
        }
    }
}
