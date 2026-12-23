use core::fmt;

use crate::{
    value::{ByteCounter, ByteWriter},
    Callback, CallbackReturn, Context, Error, Integer, Table, TypeError, Value,
};

/// Load the `debug` library, which only contains `debug.traceback`.
///
/// The other functions of PUC-Rio Lua would allow scripts to break the isolation of their variables, or
/// depend on details of the VM.
pub fn load_debug<'gc>(ctx: Context<'gc>) {
    let debug = Table::new(&ctx);

    debug.set_field(
        ctx,
        "traceback",
        Callback::from_fn(&ctx, |ctx, exec, mut stack| {
            let (thread, first) = match stack.get(0) {
                Value::Thread(thread) => (Some(thread), 1),
                _ => (None, 0),
            };
            let message = stack.get(first);
            if !matches!(
                message,
                Value::Nil | Value::String(_) | Value::Integer(_) | Value::Number(_)
            ) {
                // Other values are returned without a traceback, like in PUC-Rio Lua.
                stack.replace(ctx, message);
                return Ok(CallbackReturn::Return);
            }

            let current = exec.current_thread().thread;
            let other = thread.filter(|&thread| thread != current);
            let level = match stack.get(first + 1) {
                Value::Nil => Integer::from(other.is_none()),
                value => value.to_integer().ok_or_else(|| {
                    TypeError::new("number", value.type_name()).with_argument(first as u8 + 2)
                })?,
            };
            let level = usize::try_from(level).unwrap_or(0);

            let result = match other {
                None => build(ctx, message, &exec.traceback(ctx, level)),
                Some(thread) => match thread.traceback(ctx, level) {
                    Ok(traceback) => build(ctx, message, &traceback),
                    // A thread that is resuming another one has no frames that could be shown.
                    Err(_) => build(ctx, message, &"stack traceback:"),
                },
            }?;
            stack.replace(ctx, result);
            Ok(CallbackReturn::Return)
        }),
    );

    ctx.set_global("debug", debug);
}

/// The message, if it is not `nil`, followed by a line break and the traceback.
fn build<'gc>(
    ctx: Context<'gc>,
    message: Value<'gc>,
    traceback: &dyn fmt::Display,
) -> Result<Value<'gc>, Error<'gc>> {
    /// Everything after a message that is a string, which may contain arbitrary bytes.
    struct Rest<'gc, 'a> {
        number: Option<Value<'gc>>,
        has_message: bool,
        traceback: &'a dyn fmt::Display,
    }

    impl<'gc, 'a> fmt::Display for Rest<'gc, 'a> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            if let Some(number) = self.number {
                write!(f, "{}", number.display())?;
            }
            if self.has_message {
                f.write_str("\n")?;
            }
            self.traceback.fmt(f)
        }
    }

    let (bytes, number): (&[u8], _) = match message {
        Value::Nil => (&[], None),
        Value::String(s) => (s.as_bytes(), None),
        number => (&[], Some(number)),
    };
    let rest = Rest {
        number,
        has_message: !message.is_nil(),
        traceback,
    };
    let mut len = ByteCounter(bytes.len());
    fmt::write(&mut len, format_args!("{rest}")).map_err(|_| ctx.memory_error())?;
    let string = ctx
        .try_build_string(len.0, |buffer| {
            let mut writer = ByteWriter(buffer);
            writer.write_bytes(bytes);
            let _ = fmt::write(&mut writer, format_args!("{rest}"));
        })
        .map_err(|_| ctx.memory_error())?;
    Ok(Value::String(string))
}
