use core::pin::Pin;

use issimo_gc::Collect;

use crate::{
    error::ErrorMessage, meta_ops, thread::string_error, BoxSequence, Callback, CallbackReturn,
    Context, Error, Execution, Function, Sequence, SequencePoll, Stack, Table, Thread, ThreadMode,
};

use super::base::PCall;

pub fn load_coroutine<'gc>(ctx: Context<'gc>) {
    let coroutine = Table::new(&ctx);

    coroutine.set_field(
        ctx,
        "create",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let Ok(thread) = Thread::try_new(ctx) else {
                return Ok(CallbackReturn::Retry);
            };
            thread
                .start_suspended(&ctx, meta_ops::call(ctx, stack.get(0))?)
                .unwrap();
            stack.replace(ctx, thread);
            Ok(CallbackReturn::Return)
        }),
    );

    coroutine.set_field(
        ctx,
        "resume",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let thread: Thread = stack.from_front(ctx)?;
            Ok(CallbackReturn::Resume {
                thread,
                then: Some(BoxSequence::new(&ctx, PCall)),
            })
        }),
    );

    coroutine.set_field(
        ctx,
        "continue",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let thread: Thread = stack.from_front(ctx)?;
            Ok(CallbackReturn::Resume { thread, then: None })
        }),
    );

    coroutine.set_field(
        ctx,
        "status",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let thread: Thread = stack.consume(ctx)?;
            stack.replace(
                ctx,
                match thread.mode() {
                    ThreadMode::Stopped => "dead",
                    ThreadMode::Running => "running",
                    // This one has resumed another coroutine.
                    ThreadMode::Normal | ThreadMode::Waiting => "normal",
                    ThreadMode::Result | ThreadMode::Suspended => "suspended",
                },
            );
            Ok(CallbackReturn::Return)
        }),
    );

    coroutine.set_field(
        ctx,
        "yield",
        Callback::from_fn(&ctx, |_, _, _| {
            Ok(CallbackReturn::Yield {
                to_thread: None,
                then: None,
            })
        }),
    );

    coroutine.set_field(
        ctx,
        "yieldto",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let thread: Thread = stack.from_front(ctx)?;
            Ok(CallbackReturn::Yield {
                to_thread: Some(thread),
                then: None,
            })
        }),
    );

    coroutine.set_field(
        ctx,
        "running",
        Callback::from_fn(&ctx, |ctx, exec, mut stack| {
            let current_thread = exec.current_thread();
            stack.replace(ctx, (current_thread.thread, current_thread.is_main));
            Ok(CallbackReturn::Return)
        }),
    );

    coroutine.set_field(
        ctx,
        "isyieldable",
        Callback::from_fn(&ctx, |ctx, exec, mut stack| {
            let current = exec.current_thread();
            let is_main = match stack.consume::<Option<Thread>>(ctx)? {
                Some(thread) if thread != current.thread => false,
                _ => current.is_main,
            };
            stack.replace(ctx, !is_main);
            Ok(CallbackReturn::Return)
        }),
    );

    coroutine.set_field(
        ctx,
        "close",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let thread: Thread = stack.consume(ctx)?;
            match thread.mode() {
                // Its variables are closed by the coroutine that has called `coroutine.close`.
                _ if thread.is_closing() => {
                    Err(ErrorMessage("cannot close a running coroutine").into())
                }
                ThreadMode::Stopped | ThreadMode::Suspended => {
                    thread.set_closing(&ctx);
                    Ok(CallbackReturn::Sequence(BoxSequence::new(
                        &ctx,
                        CloseThread {
                            // Like in PUC-Rio Lua, a coroutine that has failed returns its error once.
                            error: thread.take_error(&ctx),
                            thread,
                        },
                    )))
                }
                ThreadMode::Running => Err(ErrorMessage("cannot close a running coroutine").into()),
                _ => Err(ErrorMessage("cannot close a normal coroutine").into()),
            }
        }),
    );

    coroutine.set_field(
        ctx,
        "wrap",
        Callback::from_fn(&ctx, |ctx, _, mut stack| {
            let function: Function = stack.consume(ctx)?;
            let Ok(thread) = Thread::try_new(ctx) else {
                stack.replace(ctx, function);
                return Ok(CallbackReturn::Retry);
            };
            thread.start_suspended(&ctx, function)?;
            let resume = Callback::from_fn_with(&ctx, thread, |&thread, ctx, _, _| {
                Ok(CallbackReturn::Resume {
                    thread,
                    then: Some(BoxSequence::new(&ctx, Wrapped)),
                })
            });
            stack.replace(ctx, resume);
            Ok(CallbackReturn::Return)
        }),
    );

    ctx.set_global("coroutine", coroutine);
}

/// Closes all variables of a coroutine, and then the coroutine.
#[derive(Collect)]
#[collect(no_drop)]
struct CloseThread<'gc> {
    thread: Thread<'gc>,
    error: Option<Error<'gc>>,
}

impl<'gc> Sequence<'gc> for CloseThread<'gc> {
    fn poll(
        mut self: Pin<&mut Self>,
        ctx: Context<'gc>,
        _exec: Execution<'gc, '_>,
        mut stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        while let Some(value) = self.thread.pop_to_close(&ctx) {
            match meta_ops::close(ctx, value) {
                Ok(function) => {
                    stack.replace(ctx, (value, self.error.clone()));
                    return Ok(SequencePoll::Call {
                        function,
                        bottom: 0,
                    });
                }
                Err(err) => self.error = Some(string_error(ctx, format_args!("{err}"))),
            }
        }
        self.thread.reset(&ctx)?;
        match self.error.take() {
            Some(err) => stack.replace(ctx, (false, err)),
            None => stack.replace(ctx, true),
        }
        Ok(SequencePoll::Return)
    }

    fn error(
        mut self: Pin<&mut Self>,
        ctx: Context<'gc>,
        exec: Execution<'gc, '_>,
        error: Error<'gc>,
        stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        self.error = Some(error);
        self.poll(ctx, exec, stack)
    }
}

/// Adds the position to errors from a coroutine created by `coroutine.wrap`.
#[derive(Collect)]
#[collect(require_static)]
struct Wrapped;

impl<'gc> Sequence<'gc> for Wrapped {
    fn poll(
        self: Pin<&mut Self>,
        _ctx: Context<'gc>,
        _exec: Execution<'gc, '_>,
        _stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        Ok(SequencePoll::Return)
    }

    fn error(
        self: Pin<&mut Self>,
        ctx: Context<'gc>,
        exec: Execution<'gc, '_>,
        error: Error<'gc>,
        _stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        Err(match error {
            Error::Lua(err) => exec.error_with_position(ctx, err.0, 1),
            err => err,
        })
    }
}
