use core::{
    hash::{Hash, Hasher},
    mem,
};

use allocator_api2::vec;
use issimo_gc::{
    allocator_api::{self, MetricsAlloc},
    lock::RefLock,
    Collect, Gc, Mutation,
};
use thiserror::Error;

use crate::{
    thread::BadThreadMode,
    types::{FunctionRef, LineNumber},
    CallbackReturn, Context, Error, FromMultiValue, Fuel, Function, IntoMultiValue, MessageHandler,
    SequencePoll, Stack, String, Thread, ThreadMode, Value, Variadic,
};

use super::{
    debug::{add_position, callback_error, line_number, vm_error, Traceback},
    thread::{CallbackResult, Frame, LuaFrame, ThreadState},
    vm::run_vm,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutorMode {
    /// There are no threads being run and the `Executor` must be restarted to do any work.
    Stopped,
    /// Lua has errored or returned (or yielded) values that must be taken to move the `Executor` to
    /// the `Stopped` (or `Suspended`) state.
    Result,
    /// There is an active thread in the `ThreadMode::Normal` state and it is can be run with
    /// `Executor::step`.
    Normal,
    /// The main thread has yielded and is waiting on being resumed.
    Suspended,
    /// The `Executor` is currently inside its own `Executor::step` function.
    Running,
}

#[derive(Debug, Copy, Clone, Error)]
#[error("bad executor mode: {found:?}, expected {expected:?}")]
pub struct BadExecutorMode {
    pub found: ExecutorMode,
    pub expected: ExecutorMode,
}

#[derive(Debug, Collect)]
#[collect(no_drop)]
pub struct ExecutorState<'gc> {
    thread_stack: vec::Vec<Thread<'gc>, MetricsAlloc<'gc>>,
}

pub type ExecutorInner<'gc> = RefLock<ExecutorState<'gc>>;

/// The entry-point for the Lua VM.
///
/// An `Executor` runs networks of [`Thread`]s that may depend on each other and may yield
/// control back and forth. All Lua code that is run is done so directly or indirectly by calling
/// [`Executor::step`].
///
/// # Panics
///
/// `Executor` is dangerous to use from within any kind of Lua callback. It it not meant to be used
/// reentrantly, and calling `Executor` methods from within a callback which it itself is running
/// (other than `Executor::mode`) will panic. Additionally, even if an independent `Executor` is
/// used, cross-thread upvalues can still panic when an inner `Executor` tries to change an upvalue
/// in a `Thread` that an outer `Executor` has mutably borrowed.
///
/// `Executor`s are not meant to be used from callbacks at all, and `Executor`s should not be
/// nested. Instead, use the normal mechanisms for callbacks to call Lua code so that everything is
/// run by the same `Executor` which called the callback.
#[derive(Debug, Copy, Clone, Collect)]
#[collect(no_drop)]
pub struct Executor<'gc>(Gc<'gc, ExecutorInner<'gc>>);

impl<'gc> PartialEq for Executor<'gc> {
    fn eq(&self, other: &Executor<'gc>) -> bool {
        Gc::ptr_eq(self.0, other.0)
    }
}

impl<'gc> Eq for Executor<'gc> {}

impl<'gc> Hash for Executor<'gc> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Gc::id(self.0).hash(state)
    }
}

impl<'gc> Executor<'gc> {
    // This is a prime number, so that garbage is not collected at the same instruction of a small loop every
    // time. Registers that are not used anymore can still refer to an object at some of them.
    const VM_GRANULARITY: u32 = 61;

    pub(super) const FUEL_PER_CALLBACK: i32 = 8;
    const FUEL_PER_SEQ_STEP: i32 = 4;
    pub(super) const FUEL_PER_STEP: i32 = 4;

    /// Memory that must be available for callbacks, as not everything can return an error.
    pub(super) const MEMORY_HEADROOM: usize = 128 * core::mem::size_of::<usize>();

    /// Creates a new `Executor` with a stopped main thread.
    pub fn new(ctx: Context<'gc>) -> Self {
        Self::run(&ctx, Thread::new(ctx)).unwrap()
    }

    /// Creates a new `Executor` that begins running the given [`Thread`].
    ///
    /// If the provided thread is in [`ThreadMode::Waiting`] or [`ThreadMode::Running`], then this
    /// will return `Err(BadThreadMode)`.
    pub fn run(mc: &Mutation<'gc>, thread: Thread<'gc>) -> Result<Self, BadThreadMode> {
        let executor = Executor(Gc::new(
            mc,
            RefLock::new(ExecutorState {
                thread_stack: vec::Vec::new_in(MetricsAlloc::new(mc)),
            }),
        ));
        executor.reset(mc, thread)?;
        Ok(executor)
    }

    pub fn from_inner(inner: Gc<'gc, ExecutorInner<'gc>>) -> Self {
        Self(inner)
    }

    pub fn into_inner(self) -> Gc<'gc, ExecutorInner<'gc>> {
        self.0
    }

    /// Creates a new `Executor` with a new [`Thread`] running the given function.
    pub fn start(
        ctx: Context<'gc>,
        function: Function<'gc>,
        args: impl IntoMultiValue<'gc>,
    ) -> Self {
        let thread = Thread::new(ctx);
        thread.start(ctx, function, args).unwrap();
        Self::run(&ctx, thread).unwrap()
    }

    pub fn mode(self) -> ExecutorMode {
        if let Ok(state) = self.0.try_borrow() {
            if state.thread_stack.len() > 1 {
                ExecutorMode::Normal
            } else {
                match state.thread_stack[0].mode() {
                    ThreadMode::Stopped => ExecutorMode::Stopped,
                    ThreadMode::Result => ExecutorMode::Result,
                    ThreadMode::Normal => ExecutorMode::Normal,
                    ThreadMode::Suspended => ExecutorMode::Suspended,
                    ThreadMode::Waiting => {
                        // This should never happen from correct `Executor` / `Thread` use. In
                        // order for the main thread to be in the `Waiting` state with no thread
                        // being waited on, that thread must have been used by two `Executor`s at
                        // one time, and the *other* `Executor` must have moved it to the `Waiting`
                        // state.
                        //
                        // We call this `ExecutorMode::Normal` since the main thread is still not in
                        // some completed state, but calling `Executor::step` will never exit this
                        // mode (only forever return a `BadThreadMode` error).
                        ExecutorMode::Normal
                    }
                    ThreadMode::Running => ExecutorMode::Running,
                }
            }
        } else {
            ExecutorMode::Running
        }
    }

    /// Runs the VM for a period of time controlled by the `fuel` parameter.
    ///
    /// The VM and callbacks will consume fuel as they run, and `Executor::step` will return as soon
    /// as `Fuel::can_continue()` returns false *and some minimal positive progress has been made*.
    ///
    /// Returns `false` if the method has exhausted its fuel, but there is more work to
    /// do, and returns `true` if no more progress can be made. If `true` is returned, then
    /// `Executor::mode()` will no longer be `ExecutorMode::Normal`.
    ///
    /// # Errors
    ///
    /// If a `Thread` being run by this `Executor` in an unexpected state, then this method will
    /// return a `BadThreadMode` error.
    ///
    /// If a `Thread` is currently in the stack of threads being run by an `Executor`, then that
    /// `Executor` expects to be the sole instance driving those threads to completion and expects
    /// that the state of these threads will not be externally changed. This rule cannot be violated
    /// from Lua or by normal `Rust` callbacks, only by purposefully misusing an `Executor` from
    /// Rust by, for example, setting a single `Thread` as the main thread of two `Executor`s
    /// at once or by manually calling [`Thread::take_result`] or [`Thread::reset`] on a thread
    /// currently being run by an `Executor`.
    ///
    /// This is considered "outside" of a normal Lua or Rust callback error since it cannot be
    /// triggered solely by Lua and likely indicates a bug in some Rust code, so this error is
    /// delivered through a separate channel than normal results and cannot be caught by Lua.
    pub fn step(self, ctx: Context<'gc>, fuel: &mut Fuel) -> Result<bool, BadThreadMode> {
        let mut state = self.0.borrow_mut(&ctx);
        // The memory usage when there has been enough memory for a callback.
        let mut probed_usage = 0;
        Ok('threads: loop {
            let mut top_thread = state.thread_stack.last().copied().unwrap();
            let mut res_thread = None;
            match top_thread.mode() {
                ThreadMode::Normal => {}
                ThreadMode::Running => {
                    panic!("`Executor` thread already running")
                }
                ThreadMode::Stopped | ThreadMode::Suspended | ThreadMode::Result
                    if state.thread_stack.len() == 1 =>
                {
                    break 'threads true;
                }
                ThreadMode::Result => {
                    state.thread_stack.pop();
                    res_thread = Some(top_thread);
                    top_thread = state.thread_stack.last().copied().unwrap();
                }
                mode => {
                    return Err(BadThreadMode {
                        found: mode,
                        expected: None,
                    })
                }
            }

            let mut top_state = top_thread.into_inner().borrow_mut(&ctx);
            let top_state = &mut *top_state;
            if let Some(res_thread) = res_thread {
                let mode = top_state.mode();
                if mode != ThreadMode::Waiting {
                    // Shenanigans have happened and the top thread has had its state externally
                    // changed.
                    return Err(BadThreadMode {
                        found: mode,
                        expected: Some(ThreadMode::Waiting),
                    });
                }

                assert!(matches!(top_state.frames.pop(), Some(Frame::WaitThread)));
                assert_eq!(res_thread.mode(), ThreadMode::Result);
                // Take the results from the res_thread and return them to our top
                // thread.
                let mut res_state = res_thread.into_inner().borrow_mut(&ctx);
                match res_state.take_result() {
                    Ok(vals) => {
                        let bottom = top_state.stack.len();
                        match top_state.reserve_stack(vals.size_hint().0) {
                            Ok(()) => {
                                top_state.stack.extend(vals);
                                top_state.return_to(bottom);
                            }
                            Err(_) => top_state.frames.push(Frame::Error(ctx.memory_error())),
                        }
                    }
                    Err(err) => {
                        top_state.frames.push(Frame::Error(err.into()));
                    }
                }
                drop(res_state);
            }

            // Continue with the same thread for as long as possible.
            while top_state.mode() == ThreadMode::Normal {
                fn do_yield<'gc>(
                    ctx: Context<'gc>,
                    thread_stack: &mut vec::Vec<Thread<'gc>, MetricsAlloc<'gc>>,
                    top_state: &mut ThreadState<'gc>,
                    to_thread: Option<Thread<'gc>>,
                    bottom: usize,
                ) {
                    if let Some(to_thread) = to_thread {
                        let count = top_state.stack.len() - bottom;
                        if to_thread.reserve_resume(&ctx, count).is_err() {
                            top_state.stack.truncate(bottom);
                            top_state.frames.push(Frame::Error(ctx.memory_error()));
                        } else if let Err(err) =
                            to_thread.resume(ctx, Variadic(top_state.stack.drain(bottom..)))
                        {
                            top_state.frames.push(Frame::Error(resume_error(ctx, err)));
                        } else {
                            top_state.frames.push(Frame::Yielded);
                            thread_stack.pop();
                            thread_stack.push(to_thread);
                        }
                    } else {
                        top_state.frames.push(Frame::Yielded);
                        top_state.frames.push(Frame::Result { bottom });
                    }
                }

                fn do_resume<'gc>(
                    ctx: Context<'gc>,
                    thread_stack: &mut vec::Vec<Thread<'gc>, MetricsAlloc<'gc>>,
                    top_state: &mut ThreadState<'gc>,
                    thread: Thread<'gc>,
                    bottom: usize,
                ) {
                    let count = top_state.stack.len() - bottom;
                    if allocator_api::try_reserve(thread_stack, 1)
                        .and_then(|_| thread.reserve_resume(&ctx, count))
                        .is_err()
                    {
                        top_state.stack.truncate(bottom);
                        top_state.frames.push(Frame::Error(ctx.memory_error()));
                    } else if let Err(err) =
                        thread.resume(ctx, Variadic(top_state.stack.drain(bottom..)))
                    {
                        top_state.frames.push(Frame::Error(resume_error(ctx, err)));
                    } else {
                        // Tail call the thread resume if we can.
                        if top_state.frames.is_empty() {
                            thread_stack.pop();
                        } else {
                            top_state.frames.push(Frame::WaitThread);
                        }
                        thread_stack.push(thread);
                    }
                }

                top_state.call_finalizer(ctx);

                let has_memory = match top_state.frames.last() {
                    // Errors must always be handled, as that is what releases memory.
                    Some(
                        Frame::Error(_)
                        | Frame::Sequence {
                            pending_error: Some(_),
                            ..
                        },
                    ) => Ok(()),
                    // All of the instructions that can allocate check for errors by themselves.
                    Some(Frame::Lua { .. }) => Ok(()),
                    // Rust code can't always return an error.
                    _ => top_state.reserve_callback(ctx, &mut probed_usage),
                };

                if has_memory.is_err() {
                    // Nothing has been done yet, so just try again if it is possible to free some
                    // memory.
                    if ctx.should_retry_allocation() {
                        fuel.interrupt();
                    } else {
                        if let Some(&Frame::Callback { bottom, .. }) = top_state.frames.last() {
                            top_state.frames.pop();
                            top_state.stack.truncate(bottom);
                        }
                        top_state.frames.push(Frame::Error(ctx.memory_error()));
                    }
                } else {
                    // The result of a callback, also if it has been called by the VM.
                    let mut called = None;
                    match top_state.frames.pop() {
                        Some(Frame::Callback { bottom, callback }) => {
                            fuel.consume(Self::FUEL_PER_CALLBACK);
                            let result = callback.call(
                                ctx,
                                Execution {
                                    executor: self,
                                    fuel,
                                    threads: &state.thread_stack,
                                    upper_frames: &top_state.frames,
                                },
                                Stack::new(&mut top_state.stack, bottom),
                            );
                            called = Some(CallbackResult {
                                bottom,
                                callback,
                                result,
                            });
                        }
                        Some(Frame::Sequence {
                            bottom,
                            mut sequence,
                            pending_error,
                        }) => {
                            fuel.consume(Self::FUEL_PER_SEQ_STEP);

                            let is_unwinding = pending_error.is_some();
                            let exec = Execution {
                                executor: self,
                                fuel,
                                threads: &state.thread_stack,
                                upper_frames: &top_state.frames,
                            };
                            let poll = if let Some(err) = pending_error {
                                sequence.error(
                                    ctx,
                                    exec,
                                    err,
                                    Stack::new(&mut top_state.stack, bottom),
                                )
                            } else {
                                sequence.poll(ctx, exec, Stack::new(&mut top_state.stack, bottom))
                            };

                            match poll {
                                Ok(SequencePoll::Pending) => {
                                    top_state.frames.push(Frame::Sequence {
                                        bottom,
                                        sequence,
                                        pending_error: None,
                                    });
                                }
                                Ok(SequencePoll::Return) => {
                                    top_state.return_to(bottom);
                                }
                                Ok(SequencePoll::Call {
                                    function,
                                    bottom: rel_bottom,
                                }) => {
                                    top_state.frames.push(Frame::Sequence {
                                        bottom,
                                        sequence,
                                        pending_error: None,
                                    });
                                    top_state.push_call_or_error(
                                        ctx,
                                        bottom + rel_bottom,
                                        function,
                                    );
                                }
                                Ok(SequencePoll::TailCall(function)) => {
                                    top_state.push_call_or_error(ctx, bottom, function);
                                }
                                Ok(SequencePoll::Yield {
                                    to_thread,
                                    bottom: rel_bottom,
                                }) => {
                                    top_state.frames.push(Frame::Sequence {
                                        bottom,
                                        sequence,
                                        pending_error: None,
                                    });
                                    do_yield(
                                        ctx,
                                        &mut state.thread_stack,
                                        top_state,
                                        to_thread,
                                        bottom + rel_bottom,
                                    );
                                }
                                Ok(SequencePoll::TailYield(to_thread)) => {
                                    do_yield(
                                        ctx,
                                        &mut state.thread_stack,
                                        top_state,
                                        to_thread,
                                        bottom,
                                    );
                                }
                                Ok(SequencePoll::Resume {
                                    thread,
                                    bottom: rel_bottom,
                                }) => {
                                    top_state.frames.push(Frame::Sequence {
                                        bottom,
                                        sequence,
                                        pending_error: None,
                                    });
                                    do_resume(
                                        ctx,
                                        &mut state.thread_stack,
                                        top_state,
                                        thread,
                                        bottom + rel_bottom,
                                    );
                                }
                                Ok(SequencePoll::TailResume(thread)) => {
                                    do_resume(
                                        ctx,
                                        &mut state.thread_stack,
                                        top_state,
                                        thread,
                                        bottom,
                                    );
                                }
                                Err(error) => {
                                    let error =
                                        callback_error(ctx, top_state.frames.last(), None, error);
                                    top_state.stack.truncate(bottom);
                                    top_state.frames.push(Frame::Error(error));
                                    top_state.is_callback_error = true;
                                    // The message handler has already been called for an error that this
                                    // sequence only passes on.
                                    top_state.is_error_handled = is_unwinding
                                        && matches!(
                                            sequence.message_handler(),
                                            MessageHandler::Propagate
                                        );
                                }
                            }
                        }
                        Some(frame @ Frame::Lua { .. }) => {
                            top_state.frames.push(frame);

                            let lua_frame = LuaFrame {
                                state: top_state,
                                thread: top_thread,
                                fuel,
                                executor: self,
                                threads: &state.thread_stack,
                                probed_usage: &mut probed_usage,
                                called: &mut called,
                            };
                            match run_vm(ctx, lua_frame, Self::VM_GRANULARITY) {
                                Err(err) => {
                                    let is_memory_error = err.is_out_of_memory();
                                    let retry = is_memory_error && ctx.should_retry_allocation();
                                    if retry {
                                        fuel.interrupt();
                                    }
                                    match top_state.frames.last_mut() {
                                        // Instructions do not modify anything before they fail due to a
                                        // lack of memory, so go back to the one that has just failed.
                                        Some(Frame::Lua { pc, .. }) if retry => *pc -= 1,
                                        _ if is_memory_error => {
                                            top_state.frames.push(Frame::Error(ctx.memory_error()))
                                        }
                                        _ => {
                                            let err = vm_error(ctx, top_state.frames.last(), err);
                                            top_state.frames.push(Frame::Error(err));
                                        }
                                    }
                                }
                                Ok(instructions_run) => {
                                    fuel.consume(instructions_run.try_into().unwrap());
                                }
                            }
                        }
                        Some(Frame::Error(err)) => {
                            let in_callback = mem::take(&mut top_state.is_callback_error);
                            if let Some(handler) = top_state.take_message_handler(&err) {
                                top_state.call_message_handler(ctx, handler, err, in_callback);
                            } else {
                                top_state.unwind_frame(ctx, fuel, err);
                            }
                        }
                        _ => panic!("tried to step invalid frame type"),
                    }

                    if let Some(CallbackResult {
                        bottom,
                        callback,
                        result,
                    }) = called
                    {
                        match result {
                            Ok(CallbackReturn::Retry) => {
                                if ctx.should_retry_allocation() {
                                    top_state.frames.push(Frame::Callback { bottom, callback });
                                    fuel.interrupt();
                                } else {
                                    top_state.stack.truncate(bottom);
                                    top_state.frames.push(Frame::Error(ctx.memory_error()));
                                }
                            }
                            Ok(CallbackReturn::Return) => {
                                top_state.return_to(bottom);
                            }
                            Ok(CallbackReturn::Sequence(sequence)) => {
                                top_state.frames.push(Frame::Sequence {
                                    bottom,
                                    sequence,
                                    pending_error: None,
                                });
                            }
                            Ok(CallbackReturn::Call { function, then }) => {
                                if let Some(sequence) = then {
                                    top_state.frames.push(Frame::Sequence {
                                        bottom,
                                        sequence,
                                        pending_error: None,
                                    });
                                }
                                top_state.push_call_or_error(ctx, bottom, function);
                            }
                            Ok(CallbackReturn::Yield { to_thread, then }) => {
                                if let Some(sequence) = then {
                                    top_state.frames.push(Frame::Sequence {
                                        bottom,
                                        sequence,
                                        pending_error: None,
                                    });
                                }
                                do_yield(
                                    ctx,
                                    &mut state.thread_stack,
                                    top_state,
                                    to_thread,
                                    bottom,
                                );
                            }
                            Ok(CallbackReturn::Resume { thread, then }) => {
                                if let Some(sequence) = then {
                                    top_state.frames.push(Frame::Sequence {
                                        bottom,
                                        sequence,
                                        pending_error: None,
                                    });
                                }
                                do_resume(ctx, &mut state.thread_stack, top_state, thread, bottom);
                            }
                            Err(err) => {
                                let err = callback_error(
                                    ctx,
                                    top_state.frames.last(),
                                    Some(callback),
                                    err,
                                );
                                top_state.stack.truncate(bottom);
                                top_state.frames.push(Frame::Error(err));
                                top_state.is_callback_error = true;
                            }
                        }
                    }
                }

                ctx.progress();
                fuel.consume(Self::FUEL_PER_STEP);

                if !fuel.should_continue() {
                    break 'threads false;
                }
                if state.thread_stack.last() != Some(&top_thread) {
                    break;
                }
            }
        })
    }

    pub fn take_result<T: FromMultiValue<'gc>>(
        self,
        ctx: Context<'gc>,
    ) -> Result<Result<T, Error<'gc>>, BadExecutorMode> {
        let mode = self.mode();
        if mode == ExecutorMode::Result {
            let state = self.0.borrow();
            Ok(state.thread_stack[0].take_result(ctx).unwrap())
        } else {
            Err(BadExecutorMode {
                found: mode,
                expected: ExecutorMode::Result,
            })
        }
    }

    pub fn resume(
        self,
        ctx: Context<'gc>,
        args: impl IntoMultiValue<'gc>,
    ) -> Result<(), BadExecutorMode> {
        let mode = self.mode();
        if mode == ExecutorMode::Suspended {
            let state = self.0.borrow();
            state.thread_stack[0].resume(ctx, args).unwrap();
            Ok(())
        } else {
            Err(BadExecutorMode {
                found: mode,
                expected: ExecutorMode::Suspended,
            })
        }
    }

    pub fn resume_err(self, mc: &Mutation<'gc>, error: Error<'gc>) -> Result<(), BadExecutorMode> {
        let mode = self.mode();
        if mode == ExecutorMode::Suspended {
            let state = self.0.borrow();
            state.thread_stack[0].resume_err(mc, error).unwrap();
            Ok(())
        } else {
            Err(BadExecutorMode {
                found: mode,
                expected: ExecutorMode::Suspended,
            })
        }
    }

    /// Reset this `Executor` entirely, leaving it with a stopped main thread. Equivalent to
    /// creating a new executor with `Executor::new`.
    pub fn stop(self, mc: &Mutation<'gc>) {
        let mut state = self.0.borrow_mut(mc);
        state.thread_stack.truncate(1);
        state.thread_stack[0].reset(mc).unwrap();
    }

    /// Reset this `Executor` entirely and begins running the given thread.
    ///
    /// This is equivalent to creating a new executor with `Executor::run`.
    pub fn reset(self, mc: &Mutation<'gc>, thread: Thread<'gc>) -> Result<(), BadThreadMode> {
        let thread_mode = thread.mode();
        if matches!(thread_mode, ThreadMode::Waiting | ThreadMode::Running) {
            return Err(BadThreadMode {
                found: thread_mode,
                expected: Some(ThreadMode::Normal),
            });
        }
        let mut state = self.0.borrow_mut(mc);
        state.thread_stack.clear();
        state.thread_stack.push(thread);
        Ok(())
    }

    /// Reset this `Executor` entirely and begins running the given function, equivalent to
    /// creating a new executor with `Executor::start`.
    pub fn restart(
        self,
        ctx: Context<'gc>,
        function: Function<'gc>,
        args: impl IntoMultiValue<'gc>,
    ) {
        let mut state = self.0.borrow_mut(&ctx);
        state.thread_stack.truncate(1);
        state.thread_stack[0].reset(&ctx).unwrap();
        state.thread_stack[0].start(ctx, function, args).unwrap();
    }
}

/// The error if a coroutine can't be resumed, with the same message as in PUC-Rio Lua.
fn resume_error<'gc>(ctx: Context<'gc>, err: BadThreadMode) -> Error<'gc> {
    let message: &'static str = if err.found == ThreadMode::Stopped {
        "cannot resume dead coroutine"
    } else {
        "cannot resume non-suspended coroutine"
    };
    Value::String(ctx.intern_static(message.as_bytes())).into()
}

/// Execution state passed to callbacks when they are run by an `Executor`.
pub struct Execution<'gc, 'a> {
    pub(super) executor: Executor<'gc>,
    pub(super) fuel: &'a mut Fuel,
    pub(super) threads: &'a [Thread<'gc>],
    pub(super) upper_frames: &'a [Frame<'gc>],
}

impl<'gc, 'a> Execution<'gc, 'a> {
    pub fn reborrow(&mut self) -> Execution<'gc, '_> {
        Execution {
            executor: self.executor,
            fuel: self.fuel,
            threads: self.threads,
            upper_frames: self.upper_frames,
        }
    }

    /// The fuel parameter passed to `Executor::step`.
    pub fn fuel(&mut self) -> &mut Fuel {
        self.fuel
    }

    /// The curently executing Thread.
    pub fn current_thread(&self) -> CurrentThread<'gc> {
        CurrentThread {
            thread: *self.threads.last().unwrap(),
            is_main: self.threads.len() == 1,
        }
    }

    /// The curently running Executor.
    ///
    /// Do not call methods on this from callbacks! This is provided only for identification
    /// purposes, so that callbacks can identify which executor that is currently executing them, or
    /// to store the pointer somewhere.
    pub fn executor(&self) -> Executor<'gc> {
        self.executor
    }

    /// If the function we are returning to is Lua, returns information about the Lua frame we are
    /// returning to.
    pub fn upper_lua_frame(&self) -> Option<UpperLuaFrame<'gc>> {
        let Some(Frame::Lua { closure, pc, .. }) = self.upper_frames.last() else {
            return None;
        };

        let proto = closure.prototype();
        Some(UpperLuaFrame {
            chunk_name: proto.chunk_name,
            current_function: proto.reference,
            // The previously executed instruction for a callback should be the Call opcode. There are no
            // line numbers if they have been stripped from precompiled bytecode.
            current_line: line_number(&proto, *pc - 1).unwrap_or(LineNumber(0)),
        })
    }

    /// The functions that are running in the current thread, like `debug.traceback` shows them.
    ///
    /// Level 0 is this callback, level 1 the function that has called it, and so on. The levels below the
    /// given one are not shown. In a message handler of `xpcall`, this includes the function that has raised
    /// the error.
    pub fn traceback(&self, ctx: Context<'gc>, level: usize) -> Traceback<'gc, '_> {
        Traceback::of_execution(ctx, self.upper_frames, level)
    }

    /// Add the position in the source code to an error message, like `error` does. Other values are not
    /// changed.
    ///
    /// Level 1 is the function that has called this callback, level 2 is the one that called that function,
    /// and so on. Nothing is added if this is not a Lua function.
    pub fn error_with_position(
        &self,
        ctx: Context<'gc>,
        error: Value<'gc>,
        level: usize,
    ) -> Error<'gc> {
        let frame = level
            .checked_sub(1)
            .and_then(|i| self.upper_frames.iter().rev().nth(i));
        add_position(ctx, frame, error)
    }
}

pub struct CurrentThread<'gc> {
    pub thread: Thread<'gc>,
    pub is_main: bool,
}

pub struct UpperLuaFrame<'gc> {
    pub chunk_name: String<'gc>,
    pub current_function: FunctionRef<String<'gc>>,
    pub current_line: LineNumber,
}
