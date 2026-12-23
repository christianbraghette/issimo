use alloc::{rc::Rc, vec::Vec};
use core::{
    cell::Cell,
    fmt::{self, Write},
    pin::Pin,
};

use issimo_gc::Collect;

use crate::{
    meta_ops::{self, MetaResult},
    BoxSequence, Callback, CallbackReturn, Context, Error, Execution, Sequence, SequencePoll,
    Stack, TypeError, Value,
};

/// Load the `print` function, using the given function for output.
///
/// The output of a single call to `print` is provided in multiple pieces, the last one is always
/// `b"\n"`.
pub fn load_print<'gc>(ctx: Context<'gc>, write: impl Fn(&[u8]) + 'static) {
    struct Output<'a>(&'a dyn Fn(&[u8]));

    impl<'a> Write for Output<'a> {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            (self.0)(s.as_bytes());
            Ok(())
        }
    }

    let write: Rc<dyn Fn(&[u8])> = Rc::new(write);

    ctx.set_global(
        "print",
        Callback::from_fn(&ctx, move |ctx, _, mut stack| {
            #[derive(Collect)]
            #[collect(require_static)]
            struct PrintSeq {
                first: bool,
                write: Rc<dyn Fn(&[u8])>,
            }

            impl<'gc> Sequence<'gc> for PrintSeq {
                fn message_handler(self: Pin<&mut Self>) -> crate::MessageHandler<'gc> {
                    crate::MessageHandler::Propagate
                }

                fn poll(
                    mut self: Pin<&mut Self>,
                    ctx: Context<'gc>,
                    _exec: Execution<'gc, '_>,
                    mut stack: Stack<'gc, '_>,
                ) -> Result<SequencePoll<'gc>, Error<'gc>> {
                    while let Some(value) = stack.pop_back() {
                        match meta_ops::tostring(ctx, value)? {
                            MetaResult::Value(v) => {
                                if self.first {
                                    self.first = false;
                                } else {
                                    (self.write)(b"\t");
                                }
                                if let Value::String(s) = v {
                                    (self.write)(s.as_bytes());
                                } else {
                                    write!(Output(&*self.write), "{}", v.display())?;
                                }
                            }
                            MetaResult::Call(call) => {
                                let bottom = stack.len();
                                stack.extend(call.args);
                                return Ok(SequencePoll::Call {
                                    function: call.function,
                                    bottom,
                                });
                            }
                        }
                    }

                    (self.write)(b"\n");
                    Ok(SequencePoll::Return)
                }
            }

            stack[..].reverse();

            Ok(CallbackReturn::Sequence(BoxSequence::new(
                &ctx,
                PrintSeq {
                    first: true,
                    write: write.clone(),
                },
            )))
        }),
    );
}

/// Load the `warn` function, using the given function for output.
///
/// The function is called once for every warning, with the arguments of `warn` as pieces of the message,
/// which has no line break at the end. Warnings are on from the start, the control messages `"@on"` and
/// `"@off"` change this. Other messages that start with `@` are ignored.
pub fn load_warn<'gc>(ctx: Context<'gc>, write: impl Fn(&[&[u8]]) + 'static) {
    let is_on = Rc::new(Cell::new(true));
    ctx.set_global(
        "warn",
        Callback::from_fn(&ctx, move |ctx, _, mut stack| {
            if stack.is_empty() {
                return Err(TypeError::new("string", "no value").with_argument(1).into());
            }
            for i in 0..stack.len() {
                let value = stack.get(i);
                match value.into_string(ctx) {
                    Some(s) => stack[i] = Value::String(s),
                    None => {
                        return Err(TypeError::new("string", value.type_name())
                            .with_argument(i as u8 + 1)
                            .into())
                    }
                }
            }
            if let [Value::String(message)] = stack[..] {
                match message.as_bytes() {
                    b"@on" => is_on.set(true),
                    b"@off" => is_on.set(false),
                    [b'@', ..] => {}
                    _ if is_on.get() => write(&[message.as_bytes()]),
                    _ => {}
                }
            } else if is_on.get() {
                let pieces: Vec<&[u8]> = stack[..]
                    .iter()
                    .map(|value| match value {
                        Value::String(s) => s.as_bytes(),
                        _ => unreachable!(),
                    })
                    .collect();
                write(&pieces);
            }
            stack.clear();
            Ok(CallbackReturn::Return)
        }),
    );
}
