use core::fmt;

use issimo_gc::{Collect, Finalization, Gc};

use crate::{
    num::{display_number, IntegerDigits},
    Callback, Closure, Constant, Function, Integer, Number, String, Table, Thread, UserData,
};

/// The single data type for all Lua variables.
///
/// Every value that Lua code can manipulate directly is ultimately a some kind of `Value`.
#[derive(Debug, Copy, Clone, Collect)]
#[collect(no_drop)]
pub enum Value<'gc> {
    Nil,
    Boolean(bool),
    Integer(Integer),
    Number(Number),
    String(String<'gc>),
    Table(Table<'gc>),
    Function(Function<'gc>),
    Thread(Thread<'gc>),
    UserData(UserData<'gc>),
}

impl<'gc> Default for Value<'gc> {
    fn default() -> Self {
        Value::Nil
    }
}

impl<'gc> Value<'gc> {
    pub fn type_name(self) -> &'static str {
        match self {
            Value::Nil => "nil",
            Value::Boolean(_) => "boolean",
            Value::Integer(_) | Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Table(_) => "table",
            Value::Function(_) => "function",
            Value::Thread(_) => "thread",
            Value::UserData(_) => "userdata",
        }
    }

    /// Returns a proxy object which can display any `Value`.
    ///
    /// [`Value::Nil`] is printed as "nil", and booleans and integers as they would be from Rust. Numbers
    /// have the same format as in PUC-Rio Lua, see [`display_number`].
    ///
    /// [`Value::String`] is printed using the [`String::display_lossy`] method, which displays
    /// strings in a lossy fashion if they are not UTF-8 internally.
    ///
    /// [`Value::Table`]s, [`Value::Function`]s, [`Value::Thread`]s, and [`Value::UserData`]
    /// are all printed as `"typename: {:p}"`, where 'typename' is the value returned by
    /// [`Value::type_name`].
    pub fn display(self) -> impl fmt::Display + 'gc {
        struct ValueDisplay<'gc>(Value<'gc>);

        impl<'gc> fmt::Display for ValueDisplay<'gc> {
            fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> core::fmt::Result {
                match self.0 {
                    Value::Nil => write!(fmt, "nil"),
                    Value::Boolean(b) => write!(fmt, "{}", b),
                    Value::Integer(i) => write!(fmt, "{}", i),
                    Value::Number(f) => write!(fmt, "{}", display_number(f)),
                    Value::String(s) => write!(fmt, "{}", s.display_lossy()),
                    Value::Table(t) => write!(fmt, "table: {:p}", Gc::id(t.into_inner())),
                    Value::Function(Function::Closure(c)) => {
                        write!(fmt, "function: {:p}", Gc::id(c.into_inner()))
                    }
                    Value::Function(Function::Callback(c)) => {
                        write!(fmt, "function: {:p}", Gc::id(c.into_inner()))
                    }
                    Value::Thread(t) => write!(fmt, "thread: {:p}", Gc::id(t.into_inner())),
                    Value::UserData(u) => {
                        write!(fmt, "userdata: {:p}", Gc::id(u.into_inner()))
                    }
                }
            }
        }

        ValueDisplay(self)
    }

    pub(crate) fn debug_shallow(self) -> impl fmt::Debug + 'gc {
        struct ShallowDebug<'gc>(Value<'gc>);

        impl<'gc> fmt::Debug for ShallowDebug<'gc> {
            fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> core::fmt::Result {
                match self.0 {
                    Value::Table(t) => {
                        write!(fmt, "Value::Table({:p})", Gc::id(t.into_inner()))
                    }
                    Value::Function(Function::Closure(c)) => {
                        write!(
                            fmt,
                            "Value::Function(Function::Closure({:p}))",
                            Gc::id(c.into_inner())
                        )
                    }
                    Value::Function(Function::Callback(c)) => {
                        write!(
                            fmt,
                            "Value::Function(Function::Callback({:p}))",
                            Gc::id(c.into_inner())
                        )
                    }
                    Value::Thread(t) => {
                        write!(fmt, "Value::Thread({:p})", Gc::id(t.into_inner()))
                    }
                    Value::UserData(u) => {
                        write!(fmt, "Value::UserData({:p})", Gc::id(u.into_inner()))
                    }
                    v => write!(fmt, "{:?}", v),
                }
            }
        }

        ShallowDebug(self)
    }

    /// The identity of an object, which does not change as long as it exists.
    pub(crate) fn object_id(self) -> Option<*const ()> {
        Some(match self {
            Value::Nil | Value::Boolean(_) | Value::Integer(_) | Value::Number(_) => return None,
            Value::String(s) => Gc::id(s.into_inner()),
            Value::Table(t) => Gc::id(t.into_inner()),
            Value::Function(Function::Closure(c)) => Gc::id(c.into_inner()),
            Value::Function(Function::Callback(c)) => Gc::id(c.into_inner()),
            Value::Thread(t) => Gc::id(t.into_inner()),
            Value::UserData(u) => Gc::id(u.into_inner()),
        })
    }

    pub fn is_nil(self) -> bool {
        matches!(self, Value::Nil)
    }

    /// Lua `nil` and `false` are false, anything else is true.
    pub fn to_bool(self) -> bool {
        match self {
            Value::Nil => false,
            Value::Boolean(false) => false,
            _ => true,
        }
    }

    /// Whether this is an object that is going to be freed by the current garbage collection.
    pub(crate) fn is_dead(self, fc: &Finalization<'gc>) -> bool {
        match self {
            Value::Nil | Value::Boolean(_) | Value::Integer(_) | Value::Number(_) => false,
            Value::String(s) => Gc::is_dead(fc, s.into_inner()),
            Value::Table(t) => Gc::is_dead(fc, t.into_inner()),
            Value::Function(Function::Closure(c)) => Gc::is_dead(fc, c.into_inner()),
            Value::Function(Function::Callback(c)) => Gc::is_dead(fc, c.into_inner()),
            Value::Thread(t) => Gc::is_dead(fc, t.into_inner()),
            Value::UserData(u) => Gc::is_dead(fc, u.into_inner()),
        }
    }

    /// Keep this object alive. Returns false if it already is.
    pub(crate) fn resurrect(self, fc: &Finalization<'gc>) -> bool {
        if !self.is_dead(fc) {
            return false;
        }
        match self {
            Value::Nil | Value::Boolean(_) | Value::Integer(_) | Value::Number(_) => {}
            Value::String(s) => Gc::resurrect(fc, s.into_inner()),
            Value::Table(t) => Gc::resurrect(fc, t.into_inner()),
            Value::Function(Function::Closure(c)) => Gc::resurrect(fc, c.into_inner()),
            Value::Function(Function::Callback(c)) => Gc::resurrect(fc, c.into_inner()),
            Value::Thread(t) => Gc::resurrect(fc, t.into_inner()),
            Value::UserData(u) => Gc::resurrect(fc, u.into_inner()),
        }
        true
    }

    /// Converts value to either a Number or an Integer, if possible.
    pub fn to_numeric(self) -> Option<Self> {
        self.to_constant()
            .and_then(|c| c.to_numeric())
            .map(|c| c.into())
    }

    /// Interprets Numbers, Integers, and Strings as a Number, if possible.
    pub fn to_number(self) -> Option<Number> {
        match self {
            Value::Number(n) => Some(n),
            _ => self.to_constant().and_then(|c| c.to_number()),
        }
    }

    /// Interprets Numbers, Integers, and Strings as an Integer, if possible.
    pub fn to_integer(self) -> Option<Integer> {
        match self {
            Value::Integer(i) => Some(i),
            _ => self.to_constant().and_then(|c| c.to_integer()),
        }
    }

    /// Interprets Numbers, Integers, and Strings as a String, otherwise returns None.
    ///
    /// If the value is a [`Value::String`], the string is returned directly. Otherwise, the
    /// returned string will always be the same as what [`Value::display`] would display.
    pub fn into_string(self, ctx: crate::Context<'gc>) -> Option<String<'gc>> {
        match self {
            Value::Integer(i) => Some(ctx.intern(IntegerDigits::new(i).as_bytes())),
            Value::Number(n) => Some(intern_display(ctx, display_number(n))),
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    /// Indicates whether the value can be implicitly converted to a [`String`]; if so,
    /// [`Value::into_string`] will always return `Some`.
    pub fn is_implicit_string(self) -> bool {
        match self {
            Value::Integer(_) => true,
            Value::Number(_) => true,
            Value::String(_) => true,
            _ => false,
        }
    }

    pub fn to_constant(self) -> Option<Constant<String<'gc>>> {
        match self {
            Value::Nil => Some(Constant::Nil),
            Value::Boolean(b) => Some(Constant::Boolean(b)),
            Value::Integer(i) => Some(Constant::Integer(i)),
            Value::Number(n) => Some(Constant::Number(n)),
            Value::String(s) => Some(Constant::String(s)),
            _ => None,
        }
    }
}

/// Convert any number to a string without allocating temporary memory.
pub(crate) fn intern_display<'gc>(ctx: crate::Context<'gc>, v: impl fmt::Display) -> String<'gc> {
    let mut len = ByteCounter(0);
    let _ = fmt::write(&mut len, format_args!("{v}"));
    ctx.build_string(len.0, |buffer| {
        let _ = fmt::write(&mut ByteWriter(buffer), format_args!("{v}"));
    })
}

/// Counts the bytes of everything that is written to it.
pub(crate) struct ByteCounter(pub usize);

impl fmt::Write for ByteCounter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0 = self.0.checked_add(s.len()).ok_or(fmt::Error)?;
        Ok(())
    }
}

/// Writes to the start of a slice, and advances it.
pub(crate) struct ByteWriter<'a>(pub &'a mut [u8]);

impl<'a> ByteWriter<'a> {
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        let (start, end) = core::mem::take(&mut self.0).split_at_mut(bytes.len());
        start.copy_from_slice(bytes);
        self.0 = end;
    }
}

impl<'a> fmt::Write for ByteWriter<'a> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.write_bytes(s.as_bytes());
        Ok(())
    }
}

impl<'gc> From<bool> for Value<'gc> {
    fn from(v: bool) -> Value<'gc> {
        Value::Boolean(v)
    }
}

impl<'gc> From<Integer> for Value<'gc> {
    fn from(v: Integer) -> Value<'gc> {
        Value::Integer(v)
    }
}

impl<'gc> From<Number> for Value<'gc> {
    fn from(v: Number) -> Value<'gc> {
        Value::Number(v)
    }
}

impl<'gc, S> From<Constant<S>> for Value<'gc>
where
    String<'gc>: From<S>,
{
    fn from(constant: Constant<S>) -> Self {
        match constant {
            Constant::Nil => Value::Nil,
            Constant::Boolean(b) => Value::Boolean(b),
            Constant::Integer(i) => Value::Integer(i),
            Constant::Number(n) => Value::Number(n),
            Constant::String(s) => Value::String(s.into()),
        }
    }
}

impl<'gc> From<String<'gc>> for Value<'gc> {
    fn from(v: String<'gc>) -> Value<'gc> {
        Value::String(v)
    }
}

impl<'gc> From<Table<'gc>> for Value<'gc> {
    fn from(v: Table<'gc>) -> Value<'gc> {
        Value::Table(v)
    }
}

impl<'gc> From<Function<'gc>> for Value<'gc> {
    fn from(v: Function<'gc>) -> Value<'gc> {
        Value::Function(v)
    }
}

impl<'gc> From<Closure<'gc>> for Value<'gc> {
    fn from(v: Closure<'gc>) -> Value<'gc> {
        Value::Function(Function::Closure(v))
    }
}

impl<'gc> From<Callback<'gc>> for Value<'gc> {
    fn from(v: Callback<'gc>) -> Value<'gc> {
        Value::Function(Function::Callback(v))
    }
}

impl<'gc> From<Thread<'gc>> for Value<'gc> {
    fn from(v: Thread<'gc>) -> Value<'gc> {
        Value::Thread(v)
    }
}

impl<'gc> From<UserData<'gc>> for Value<'gc> {
    fn from(v: UserData<'gc>) -> Value<'gc> {
        Value::UserData(v)
    }
}

#[cfg(test)]
mod tests {
    use issimo_gc::Rootable;
    use std::prelude::rust_2021::*;

    use crate::table::Table;
    use crate::{Lua, UserData};

    #[test]
    fn recursive_table_debug() {
        let mut lua = Lua::core();
        lua.enter(|ctx| {
            let table = Table::new(&ctx);
            table.set_field(ctx, "a", table);
            println!("{:?}", table);

            let table2 = Table::new(&ctx);
            table2.set_metatable(&ctx, Some(table2));
            println!("{:?}", table2);

            let combined = Table::new(&ctx);
            combined.set_field(ctx, "a", combined);
            combined.set_metatable(&ctx, Some(combined));
            println!("{:?}", combined);

            let user = UserData::new::<Rootable![()]>(&ctx, ());
            user.set_metatable(&ctx, Some(combined));
            println!("{:?}", user);
        });
    }
}
