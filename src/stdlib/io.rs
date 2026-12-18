use alloc::rc::Rc;
use core::{
    fmt::{self, Write},
    pin::Pin,
};

use gc_arena::Collect;

use crate::{
    meta_ops::{self, MetaResult},
    BoxSequence, Callback, CallbackReturn, Context, Error, Execution, Sequence, SequencePoll,
    Stack, Value,
};

#[cfg(feature = "std")]
pub fn load_io<'gc>(ctx: Context<'gc>) {
    load_print(ctx, |bytes| {
        use std::io::Write;

        // There is nothing useful that we can do if this fails.
        let mut stdout = std::io::stdout();
        let _ = stdout.write_all(bytes);
        if bytes.ends_with(b"\n") {
            let _ = stdout.flush();
        }
    });
}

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
