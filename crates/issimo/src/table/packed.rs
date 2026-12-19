//! Values that are stored without any padding, by keeping their type in another place.

use issimo_gc::{Collect, Collection};

use crate::{Callback, Closure, Function, Integer, Number, String, Table, Thread, UserData, Value};

/// The type of a [`Value`].
///
/// The numbers are the same as the compiler currently uses for `Value`, so that there is less work to do
/// when converting it. Nothing depends on this.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[repr(u8)]
pub(super) enum Tag {
    Closure = 0,
    Callback = 1,
    Nil = 2,
    Boolean = 3,
    Integer = 4,
    Number = 5,
    String = 6,
    Table = 7,
    Thread = 9,
    UserData = 10,
}

/// The contents of a [`Value`], which can only be used together with its [`Tag`].
#[derive(Copy, Clone)]
#[repr(C)]
pub(super) union Payload<'gc> {
    nil: (),
    boolean: bool,
    pub integer: Integer,
    number: Number,
    pub string: String<'gc>,
    table: Table<'gc>,
    closure: Closure<'gc>,
    callback: Callback<'gc>,
    thread: Thread<'gc>,
    userdata: UserData<'gc>,
}

impl<'gc> Payload<'gc> {
    pub const NIL: Self = Payload { nil: () };
}

// SAFETY: this does not trace anything, which is the responsibility of the types that contain it. They have to
// use `trace` with the matching tag.
unsafe impl<'gc> Collect for Payload<'gc> {
    #[inline]
    fn needs_trace() -> bool {
        true
    }
}

#[inline(always)]
pub(super) fn pack<'gc>(value: Value<'gc>) -> (Tag, Payload<'gc>) {
    match value {
        Value::Nil => (Tag::Nil, Payload::NIL),
        Value::Boolean(boolean) => (Tag::Boolean, Payload { boolean }),
        Value::Integer(integer) => (Tag::Integer, Payload { integer }),
        Value::Number(number) => (Tag::Number, Payload { number }),
        Value::String(string) => (Tag::String, Payload { string }),
        Value::Table(table) => (Tag::Table, Payload { table }),
        Value::Function(Function::Closure(closure)) => (Tag::Closure, Payload { closure }),
        Value::Function(Function::Callback(callback)) => (Tag::Callback, Payload { callback }),
        Value::Thread(thread) => (Tag::Thread, Payload { thread }),
        Value::UserData(userdata) => (Tag::UserData, Payload { userdata }),
    }
}

/// # Safety
///
/// Both must be from the same call of [`pack`].
#[inline(always)]
pub(super) unsafe fn unpack<'gc>(tag: Tag, payload: Payload<'gc>) -> Value<'gc> {
    match tag {
        Tag::Nil => Value::Nil,
        Tag::Boolean => Value::Boolean(payload.boolean),
        Tag::Integer => Value::Integer(payload.integer),
        Tag::Number => Value::Number(payload.number),
        Tag::String => Value::String(payload.string),
        Tag::Table => Value::Table(payload.table),
        Tag::Closure => Value::Function(Function::Closure(payload.closure)),
        Tag::Callback => Value::Function(Function::Callback(payload.callback)),
        Tag::Thread => Value::Thread(payload.thread),
        Tag::UserData => Value::UserData(payload.userdata),
    }
}

/// # Safety
///
/// As for [`unpack`].
#[inline]
pub(super) unsafe fn trace<'gc>(tag: Tag, payload: Payload<'gc>, cc: &Collection) {
    match tag {
        Tag::Nil | Tag::Boolean | Tag::Integer | Tag::Number => {}
        Tag::String => payload.string.trace(cc),
        Tag::Table => payload.table.trace(cc),
        Tag::Closure => payload.closure.trace(cc),
        Tag::Callback => payload.callback.trace(cc),
        Tag::Thread => payload.thread.trace(cc),
        Tag::UserData => payload.userdata.trace(cc),
    }
}
