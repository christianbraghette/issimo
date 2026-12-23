use alloc::format;
use core::{
    cell::RefMut,
    hash::{Hash, Hasher},
    mem,
};

use allocator_api2::vec;
use issimo_gc::{
    allocator_api::{self, MetricsAlloc},
    lock::RefLock,
    metrics::MemoryError,
    Collect, Finalization, Gc, GcWeak, Mutation,
};
use thiserror::Error;

use crate::{
    closure::{UpValue, UpValueState},
    fuel::count_fuel,
    meta_ops,
    table::TableError,
    types::{ConstantIndex16, RegisterIndex, VarCount},
    BoxSequence, Callback, CallbackReturn, Closure, Context, Error, Execution, Executor,
    FromMultiValue, Fuel, Function, IntoMultiValue, IntoValue, MessageHandler, Stack, Value,
};

use super::{
    debug::{string_error, Traceback},
    VMError,
};

/// The current state of a [`Thread`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadMode {
    /// No frames are on the thread and there are no available results, the thread can be started.
    Stopped,
    /// The thread has an error or has returned (or yielded) values that must be taken to move the
    /// thread back to the `Stopped` (or `Suspended`) state.
    Result,
    /// Thread has an active Lua, Callback, or Sequence frame.
    Normal,
    /// Thread has yielded and is waiting on being resumed.
    Suspended,
    /// The thread is waiting on another thread to finish.
    Waiting,
    /// A callback or sequence that this thread owns is currently being run.
    Running,
}

#[derive(Debug, Copy, Clone, Error)]
#[error("bad thread mode: {found:?}{}", if let Some(expected) = *.expected {
        format!(", expected {:?}", expected)
    } else {
        format!("")
    })]
pub struct BadThreadMode {
    pub found: ThreadMode,
    pub expected: Option<ThreadMode>,
}

pub type ThreadInner<'gc> = RefLock<ThreadState<'gc>>;

/// A Lua coroutine.
///
/// All running Lua or callback code is run as part of a larger `Thread`. `Thread`s may create other
/// `Thread`s, suspend them, resume them, and may yield to calling `Thread`s.
#[derive(Debug, Clone, Copy, Collect)]
#[collect(no_drop)]
pub struct Thread<'gc>(Gc<'gc, RefLock<ThreadState<'gc>>>);

impl<'gc> PartialEq for Thread<'gc> {
    fn eq(&self, other: &Thread<'gc>) -> bool {
        Gc::ptr_eq(self.0, other.0)
    }
}

impl<'gc> Eq for Thread<'gc> {}

impl<'gc> Hash for Thread<'gc> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Gc::id(self.0).hash(state)
    }
}

impl<'gc> Thread<'gc> {
    pub fn new(ctx: Context<'gc>) -> Thread<'gc> {
        let p = Gc::new(
            &ctx,
            RefLock::new(ThreadState {
                frames: vec::Vec::new_in(MetricsAlloc::new(&ctx)),
                stack: vec::Vec::new_in(MetricsAlloc::new(&ctx)),
                open_upvalues: vec::Vec::new_in(MetricsAlloc::new(&ctx)),
                to_close: vec::Vec::new_in(MetricsAlloc::new(&ctx)),
                is_error_handled: false,
                is_callback_error: false,
                error: None,
                is_closing: false,
            }),
        );
        ctx.finalizers().register_thread(&ctx, p);
        Thread(p)
    }

    /// Like [`Thread::new`], but returns an error if there is not enough memory.
    pub fn try_new(ctx: Context<'gc>) -> Result<Thread<'gc>, MemoryError> {
        ctx.ensure_headroom()?;
        ctx.finalizers().reserve_thread(&ctx)?;
        Ok(Self::new(ctx))
    }

    pub fn from_inner(inner: Gc<'gc, ThreadInner<'gc>>) -> Self {
        Self(inner)
    }

    pub fn into_inner(self) -> Gc<'gc, ThreadInner<'gc>> {
        self.0
    }

    pub fn mode(self) -> ThreadMode {
        match self.0.try_borrow() {
            Ok(state) => state.mode(),
            Err(_) => ThreadMode::Running,
        }
    }

    /// The functions that are running in this thread, like `debug.traceback` shows them.
    ///
    /// Level 0 is the function at the top, which for a suspended coroutine is `coroutine.yield`. The levels
    /// below the given one are not shown. Returns an error if the thread is running, use
    /// [`Execution::traceback`] for the current one.
    pub fn traceback(
        self,
        ctx: Context<'gc>,
        level: usize,
    ) -> Result<Traceback<'gc, 'gc>, BadThreadMode> {
        let state = self.0.try_borrow().map_err(|_| BadThreadMode {
            found: ThreadMode::Running,
            expected: None,
        })?;
        Ok(Traceback::of_thread(ctx, state, level))
    }

    /// If this thread is `Stopped`, start a new function with the given arguments.
    pub fn start(
        self,
        ctx: Context<'gc>,
        function: Function<'gc>,
        args: impl IntoMultiValue<'gc>,
    ) -> Result<(), BadThreadMode> {
        let mut state = self.check_mode(&ctx, ThreadMode::Stopped)?;
        assert!(state.stack.is_empty());
        state.error = None;
        state.stack.extend(args.into_multi_value(ctx));
        state.push_call(0, function);
        Ok(())
    }

    /// If this thread is `Stopped`, start a new suspended function.
    pub fn start_suspended(
        self,
        mc: &Mutation<'gc>,
        function: Function<'gc>,
    ) -> Result<(), BadThreadMode> {
        let mut state = self.check_mode(mc, ThreadMode::Stopped)?;
        state.frames.push(Frame::Start(function));
        Ok(())
    }

    /// If the thread is in the `Result` mode, take the returned (or yielded) values. Moves the
    /// thread back to the `Stopped` (or `Suspended`) mode.
    pub fn take_result<T: FromMultiValue<'gc>>(
        self,
        ctx: Context<'gc>,
    ) -> Result<Result<T, Error<'gc>>, BadThreadMode> {
        let mut state = self.check_mode(&ctx, ThreadMode::Result)?;
        Ok(state
            .take_result()
            .and_then(|vals| Ok(T::from_multi_value(ctx, vals)?)))
    }

    /// Reserve the memory needed to resume this thread with the given number of arguments. Does nothing
    /// if it is running.
    pub(crate) fn reserve_resume(self, mc: &Mutation<'gc>, args: usize) -> Result<(), MemoryError> {
        let Ok(mut state) = self.0.try_borrow_mut(mc) else {
            return Ok(());
        };
        match state.frames.last() {
            Some(&Frame::Start(function)) => state.reserve_call(mc, function, args),
            _ => state.reserve_stack(args),
        }
    }

    /// If the thread is in `Suspended` mode, resume it.
    pub fn resume(
        self,
        ctx: Context<'gc>,
        args: impl IntoMultiValue<'gc>,
    ) -> Result<(), BadThreadMode> {
        let mut state = self.check_mode(&ctx, ThreadMode::Suspended)?;

        let bottom = state.stack.len();
        state.stack.extend(args.into_multi_value(ctx));

        match state.frames.pop().expect("no frame to resume") {
            Frame::Start(function) => {
                assert!(bottom == 0 && state.open_upvalues.is_empty() && state.frames.is_empty());
                state.push_call(0, function);
            }
            Frame::Yielded => {
                state.return_to(bottom);
            }
            _ => panic!("top frame not a suspended thread"),
        }
        Ok(())
    }

    /// If the thread is in `Suspended` mode, cause an error wherever the thread was suspended.
    pub fn resume_err(self, mc: &Mutation<'gc>, error: Error<'gc>) -> Result<(), BadThreadMode> {
        let mut state = self.check_mode(mc, ThreadMode::Suspended)?;
        assert!(matches!(
            state.frames.pop(),
            Some(Frame::Start(_) | Frame::Yielded)
        ));
        state.frames.push(Frame::Error(error));
        Ok(())
    }

    /// The error that has stopped this thread, which is removed by this.
    pub(crate) fn take_error(self, mc: &Mutation<'gc>) -> Option<Error<'gc>> {
        self.0.try_borrow_mut(mc).ok()?.error.take()
    }

    /// Whether `coroutine.close` is closing the variables of this thread.
    pub(crate) fn is_closing(self) -> bool {
        self.0.try_borrow().is_ok_and(|state| state.is_closing)
    }

    pub(crate) fn set_closing(self, mc: &Mutation<'gc>) {
        if let Ok(mut state) = self.0.try_borrow_mut(mc) {
            state.is_closing = true;
        }
    }

    /// Take the next variable that has to be closed before resetting a suspended thread, beginning with the
    /// last one.
    pub(crate) fn pop_to_close(self, mc: &Mutation<'gc>) -> Option<Value<'gc>> {
        self.0.try_borrow_mut(mc).ok()?.pop_to_close(0)
    }

    /// If this thread is in any other mode than `Running`, reset the thread completely and restore
    /// it to the `Stopped` state.
    pub fn reset(self, mc: &Mutation<'gc>) -> Result<(), BadThreadMode> {
        match self.0.try_borrow_mut(mc) {
            Ok(mut state) => {
                state.reset(mc);
                Ok(())
            }
            Err(_) => Err(BadThreadMode {
                found: ThreadMode::Running,
                expected: None,
            }),
        }
    }

    /// For each open upvalue pointing to this thread, if the upvalue itself is live, then resurrect
    /// the actual value that it is pointing to.
    ///
    /// Because open upvalues keep a *weak* pointer to their parent thread, their target values will
    /// not be properly marked as live until until they are manually marked with this method. Returns true if
    /// there was any value that was not already live.
    pub(crate) fn resurrect_live_upvalues(
        self,
        fc: &Finalization<'gc>,
    ) -> Result<bool, BadThreadMode> {
        // If this thread is not dead, then none of the held stack values can be dead, so we don't
        // need to resurrect them.
        if Gc::is_dead(fc, self.0) {
            let state = self.0.try_borrow().map_err(|_| BadThreadMode {
                found: ThreadMode::Running,
                expected: None,
            })?;
            return Ok(state.resurrect_live_upvalues(fc));
        }
        Ok(false)
    }

    fn check_mode(
        &self,
        mc: &Mutation<'gc>,
        expected: ThreadMode,
    ) -> Result<RefMut<'_, ThreadState<'gc>>, BadThreadMode> {
        assert!(expected != ThreadMode::Running);
        if let Ok(state) = self.0.try_borrow_mut(mc) {
            let found = state.mode();
            if found == expected {
                Ok(state)
            } else {
                Err(BadThreadMode {
                    found,
                    expected: Some(expected),
                })
            }
        } else {
            Err(BadThreadMode {
                found: ThreadMode::Running,
                expected: Some(expected),
            })
        }
    }
}

#[derive(Debug, Copy, Clone, Collect)]
#[collect(no_drop)]
pub struct OpenUpValue<'gc> {
    thread: GcWeak<'gc, RefLock<ThreadState<'gc>>>,
    stack_index: usize,
}

impl<'gc> OpenUpValue<'gc> {
    const UPGRADE_ERR: &'static str = "thread not finalized: upvalues not closed";

    // The captured register always exists in code created by the compiler. The bytecode verifier doesn't
    // check this, other bytecode may remove it from the stack. It is then always nil, here and everywhere
    // else in this file.

    pub fn get(self, mc: &Mutation<'gc>) -> Value<'gc> {
        self.thread
            .upgrade(mc)
            .expect(Self::UPGRADE_ERR)
            .borrow()
            .stack
            .get(self.stack_index)
            .copied()
            .unwrap_or_default()
    }

    pub fn set(self, mc: &Mutation<'gc>, v: Value<'gc>) {
        let thread = self.thread.upgrade(mc).expect(Self::UPGRADE_ERR);
        if let Some(register) = thread.borrow_mut(mc).stack.get_mut(self.stack_index) {
            *register = v;
        }
    }
}

#[derive(Debug, Copy, Clone, Collect)]
#[collect(require_static)]
pub(super) enum MetaReturn {
    /// No return value is expected.
    None,
    /// Place a single return value at an index relative to the returned to function's stack bottom.
    Register(RegisterIndex),
    /// Increment the PC by one if the returned value converted to a boolean is equal to this.
    SkipIf(bool),
}

#[derive(Debug, Copy, Clone, Collect)]
#[collect(require_static)]
pub(super) enum LuaReturn {
    /// Normal function call, place return values at the bottom of the returning function's stack,
    /// as normal.
    Normal(VarCount),
    /// Synthetic metamethod call, do the operation specified in MetaReturn.
    Meta(MetaReturn),
    /// Return all values to the caller of this function.
    Tail,
    /// Call of a `__close` metamethod, ignore all values and repeat the instruction. The stack of this frame
    /// may have a variable size.
    Close,
}

#[derive(Debug, Collect)]
#[collect(no_drop)]
pub(super) enum Frame<'gc> {
    /// A running Lua frame.
    Lua {
        bottom: usize,
        closure: Closure<'gc>,
        base: usize,
        is_variable: bool,
        /// This function has replaced its caller with a tail call.
        is_tail_call: bool,
        pc: usize,
        stack_size: usize,
        expected_return: Option<LuaReturn>,
    },
    /// A frame for a running sequence. When it is the top frame, either the `poll` or `error`
    /// method will be called the next time this thread is stepped, depending on whether there is a
    /// pending error.
    Sequence {
        bottom: usize,
        sequence: BoxSequence<'gc>,
        // Will be set when unwinding has stopped at this frame. If set, this must be the top frame
        // of the stack.
        pending_error: Option<Error<'gc>>,
    },
    /// A suspended function call that has not yet been run. Must be the only frame in the stack.
    Start(Function<'gc>),
    /// A callback that has been queued but not called yet. Must be the top frame of the stack.
    Callback {
        bottom: usize,
        callback: Callback<'gc>,
    },
    /// Thread has yielded and is waiting resume. Must be the top frame of the stack or immediately
    /// below a Result frame.
    Yielded,
    /// We are waiting on an upper thread to finish. Must be the top frame of the stack.
    WaitThread,
    /// Results are waiting to be taken. Must be the top frame of the stack.
    Result { bottom: usize },
    /// An error is currently unwinding. Must be the top frame of the stack.
    Error(Error<'gc>),
    /// A message handler is running for an error, before it has been unwound. Its first return value
    /// is raised as the error, starting at the frame below this one. `in_callback` is true if the error
    /// has been raised by a Rust function that was called by the Lua frame below.
    Handler { bottom: usize, in_callback: bool },
    /// A `__close` metamethod is running while an error is unwound. When it returns, the error continues
    /// below this frame. An error of the metamethod replaces it.
    Close { bottom: usize, error: Error<'gc> },
}

#[derive(Debug, Collect)]
#[collect(no_drop)]
pub struct ThreadState<'gc> {
    pub(super) frames: vec::Vec<Frame<'gc>, MetricsAlloc<'gc>>,
    pub(super) stack: vec::Vec<Value<'gc>, MetricsAlloc<'gc>>,
    pub(super) open_upvalues: vec::Vec<UpValue<'gc>, MetricsAlloc<'gc>>,
    /// Stack indexes of all variables that have to be closed when they go out of scope, in ascending order.
    pub(super) to_close: vec::Vec<usize, MetricsAlloc<'gc>>,
    /// The `Error` frame at the top has already been given to a message handler, or it was not necessary.
    pub(super) is_error_handled: bool,
    /// The `Error` frame at the top has just been raised by a Rust function.
    pub(super) is_callback_error: bool,
    /// The error that has stopped this thread, for `coroutine.close`.
    error: Option<Error<'gc>>,
    /// `coroutine.close` is closing the variables of this thread.
    is_closing: bool,
}

impl<'gc> ThreadState<'gc> {
    pub(super) fn mode(&self) -> ThreadMode {
        match self.frames.last() {
            None => {
                debug_assert!(self.stack.is_empty() && self.open_upvalues.is_empty());
                ThreadMode::Stopped
            }
            Some(frame) => match frame {
                Frame::Lua { .. }
                | Frame::Callback { .. }
                | Frame::Sequence { .. }
                | Frame::Handler { .. }
                | Frame::Close { .. } => ThreadMode::Normal,
                Frame::Start(_) | Frame::Yielded => ThreadMode::Suspended,
                Frame::WaitThread => ThreadMode::Waiting,
                Frame::Result { .. } => ThreadMode::Result,
                Frame::Error(_) => {
                    if self.frames.len() == 1 {
                        ThreadMode::Result
                    } else {
                        ThreadMode::Normal
                    }
                }
            },
        }
    }

    /// The number of frames that can always be pushed without allocating, after a successful call to
    /// `reserve_frames`.
    const FRAME_HEADROOM: usize = 4;

    pub(super) fn reserve_frames(&mut self) -> Result<(), MemoryError> {
        allocator_api::try_reserve(&mut self.frames, Self::FRAME_HEADROOM)
    }

    /// Add a frame after calling `reserve_frames`. This creates it in place, without copying it.
    #[inline(always)]
    fn push_reserved_frame(&mut self, frame: Frame<'gc>) {
        let len = self.frames.len();
        self.frames.spare_capacity_mut()[0].write(frame);
        // SAFETY: there was space for this frame, and it is initialized now.
        unsafe { self.frames.set_len(len + 1) };
    }

    pub(super) fn reserve_stack(&mut self, additional: usize) -> Result<(), MemoryError> {
        allocator_api::try_reserve(&mut self.stack, additional)
    }

    /// Reserve the memory needed to push `extra_args` values to the stack, and then call the given
    /// function.
    ///
    /// This also makes sure that there is some memory for small objects, which the VM allocates without
    /// checking for errors in between calls.
    pub(super) fn reserve_call(
        &mut self,
        mc: &Mutation<'gc>,
        function: Function<'gc>,
        extra_args: usize,
    ) -> Result<(), MemoryError> {
        mc.ensure_headroom()?;
        self.reserve_frames()?;
        let stack_size = match function {
            Function::Closure(closure) => closure.prototype().stack_size as usize,
            Function::Callback(_) => 0,
        };
        self.reserve_stack(extra_args + stack_size)
    }

    /// Make sure that there is enough memory to call Rust code, which can't always return an error.
    ///
    /// `probed_usage` is the memory usage when there has been enough memory for it, or zero.
    #[inline]
    pub(super) fn reserve_callback(
        &mut self,
        ctx: Context<'gc>,
        probed_usage: &mut usize,
    ) -> Result<(), MemoryError> {
        self.reserve_frames()?;
        ctx.ensure_headroom()?;
        // This has to call the global allocator, so only do it when necessary.
        let usage = ctx.metrics().memory_usage();
        if usage > *probed_usage {
            ctx.probe_memory(Executor::MEMORY_HEADROOM)?;
            *probed_usage = usage;
        }
        Ok(())
    }

    /// Like `push_call`, but if there is not enough memory it pushes an error instead.
    pub(super) fn push_call_or_error(
        &mut self,
        ctx: Context<'gc>,
        bottom: usize,
        function: Function<'gc>,
    ) {
        match self.reserve_call(&ctx, function, 0) {
            Ok(()) => self.push_call(bottom, function),
            Err(_) => {
                self.stack.truncate(bottom);
                self.frames.push(Frame::Error(ctx.memory_error()));
            }
        }
    }

    /// Remove a frame because of an error, or first close one of its variables.
    pub(super) fn unwind_lua_frame(
        &mut self,
        ctx: Context<'gc>,
        frame: Frame<'gc>,
        err: Error<'gc>,
    ) {
        let Frame::Lua { bottom, .. } = frame else {
            panic!("not a Lua frame");
        };
        let Some(value) = self.pop_to_close(bottom) else {
            self.close_upvalues(&ctx, bottom);
            self.stack.truncate(bottom);
            self.frames.push(Frame::Error(err));
            return;
        };

        self.frames.push(frame);
        let function = match meta_ops::close(ctx, value) {
            Ok(function) => function,
            Err(err) => {
                self.frames
                    .push(Frame::Error(string_error(ctx, format_args!("{err}"))));
                self.is_error_handled = false;
                return;
            }
        };
        if self.reserve_call(&ctx, function, 2).is_err() {
            self.frames.push(Frame::Error(ctx.memory_error()));
            return;
        }
        let top = self.stack.len();
        self.stack
            .extend_from_slice(&[value, err.clone().into_value(ctx)]);
        self.push_reserved_frame(Frame::Close {
            bottom: top,
            error: err,
        });
        self.push_call(top, function);
    }

    /// The message handler for the error that has just been raised, if it has not been called yet.
    pub(super) fn take_message_handler(&mut self, error: &Error<'gc>) -> Option<Function<'gc>> {
        if mem::replace(&mut self.is_error_handled, true) || error.is_out_of_memory() {
            return None;
        }
        for frame in self.frames.iter_mut().rev() {
            match frame {
                Frame::Lua { .. } | Frame::Close { .. } => {}
                Frame::Sequence { sequence, .. } => match sequence.message_handler() {
                    MessageHandler::None => return None,
                    MessageHandler::Propagate => {}
                    MessageHandler::Call(handler) => return Some(handler),
                },
                _ => return None,
            }
        }
        None
    }

    /// Call a message handler on top of the frames that have raised the error.
    pub(super) fn call_message_handler(
        &mut self,
        ctx: Context<'gc>,
        handler: Function<'gc>,
        error: Error<'gc>,
        in_callback: bool,
    ) {
        if self.reserve_call(&ctx, handler, 1).is_err() {
            self.frames.push(Frame::Error(ctx.memory_error()));
            return;
        }
        let bottom = self.stack.len();
        self.push_reserved_frame(Frame::Handler {
            bottom,
            in_callback,
        });
        self.stack.push(error.to_value(ctx));
        self.push_call(bottom, handler);
        self.is_error_handled = false;
    }

    /// Unwind the frame below the `Error` frame, which has already been removed.
    pub(super) fn unwind_frame(&mut self, ctx: Context<'gc>, fuel: &mut Fuel, error: Error<'gc>) {
        match self
            .frames
            .pop()
            .expect("normal thread must have frame above error")
        {
            frame @ Frame::Lua { .. } => {
                self.unwind_lua_frame(ctx, frame, error);
            }
            Frame::Sequence {
                bottom,
                sequence,
                pending_error,
            } => {
                assert!(pending_error.is_none());
                if error.is_out_of_memory() {
                    // This sequence may handle the error and continue. Everything used by the failed
                    // function has just been released, so now is the best time to collect garbage.
                    ctx.metrics().out_of_memory();
                    fuel.interrupt();
                }
                self.frames.push(Frame::Sequence {
                    bottom,
                    sequence,
                    pending_error: Some(error),
                });
                self.is_error_handled = false;
            }
            // The message handler or a `__close` metamethod has failed. Its error replaces the original
            // one. The handler has already been called for it, or must not be called again.
            Frame::Handler { bottom, .. } | Frame::Close { bottom, .. } => {
                self.stack.truncate(bottom);
                self.frames.push(Frame::Error(error));
                self.is_error_handled = true;
            }
            _ => panic!("tried to wind through improper frame"),
        }
    }

    /// Release most of the unused memory. Stacks never shrink by themselves.
    pub(crate) fn shrink(&mut self) {
        fn shrink<T>(vec: &mut vec::Vec<T, MetricsAlloc<'_>>, headroom: usize) {
            let capacity = vec.len() + vec.len() / 4 + headroom;
            if vec.capacity() > capacity * 2 {
                allocator_api::try_shrink_to(vec, capacity);
            }
        }
        shrink(&mut self.frames, Self::FRAME_HEADROOM);
        shrink(&mut self.stack, 16);
        shrink(&mut self.open_upvalues, 4);
        shrink(&mut self.to_close, 0);
    }

    /// The index in the stack of the given register, the top frame must be a Lua frame.
    fn register_index(&self, reg: RegisterIndex) -> usize {
        match self.frames.last() {
            Some(Frame::Lua { base, .. }) => *base + reg.0 as usize,
            _ => panic!("top frame is not lua frame"),
        }
    }

    /// Pushes a new function call frame.
    ///
    /// Arguments are taken from the top of the stack starting at `bottom`, which will become the
    /// bottom of the newly pushed frame.
    pub(super) fn push_call(&mut self, bottom: usize, function: Function<'gc>) {
        match function {
            Function::Closure(closure) => {
                let proto = closure.prototype();
                let fixed_params = proto.fixed_params as usize;
                let stack_size = proto.stack_size as usize;
                let given_params = self.stack.len() - bottom;

                let var_params = if given_params > fixed_params {
                    given_params - fixed_params
                } else {
                    0
                };
                if var_params > 0 {
                    self.stack[bottom..].rotate_right(var_params);
                }
                let base = bottom + var_params;

                self.stack.resize(base + stack_size, Value::Nil);

                self.frames.push(Frame::Lua {
                    bottom,
                    closure,
                    base,
                    is_variable: false,
                    is_tail_call: false,
                    pc: 0,
                    stack_size,
                    expected_return: None,
                });
            }
            Function::Callback(callback) => {
                self.frames.push(Frame::Callback { bottom, callback });
            }
        }
    }

    /// Return to the current top frame from a popped frame.
    ///
    /// The current top frame (the frame we are returning to) must be a Lua frame, Sequence, or
    /// there must be no frames at all (in which case this will push a new `Result` frame.)
    ///
    /// `bottom` must be the bottom of the popped, returning frame, and the return values are taken
    /// from the top of the stack starting at `bottom`.
    pub(super) fn return_to(&mut self, mut bottom: usize) {
        while let Some(&Frame::Lua {
            expected_return: Some(LuaReturn::Tail),
            bottom: frame_bottom,
            ..
        }) = self.frames.last()
        {
            self.stack.drain(frame_bottom..bottom);
            self.frames.pop();
            bottom = frame_bottom;
        }

        if let Some(Frame::Close { .. }) = self.frames.last() {
            let Some(Frame::Close {
                bottom: close_bottom,
                error,
            }) = self.frames.pop()
            else {
                unreachable!()
            };
            self.stack.truncate(close_bottom);
            self.frames.push(Frame::Error(error));
            self.is_error_handled = true;
            return;
        }

        match self.frames.last_mut() {
            Some(Frame::Sequence { .. }) => {}
            Some(&mut Frame::Handler {
                bottom: handler_bottom,
                ..
            }) => {
                let error = self.stack.get(bottom).copied().unwrap_or_default();
                self.stack.truncate(handler_bottom);
                self.frames.pop();
                self.frames.push(Frame::Error(Error::from_value(error)));
                self.is_error_handled = true;
            }
            Some(Frame::Lua {
                expected_return,
                is_variable,
                base,
                stack_size,
                pc,
                ..
            }) => {
                let return_len = self.stack.len() - bottom;
                match expected_return.take() {
                    Some(LuaReturn::Normal(ret_count)) => {
                        let return_len = ret_count
                            .to_constant()
                            .map(|c| c as usize)
                            .unwrap_or(return_len);

                        self.stack.truncate(bottom + return_len);

                        *is_variable = ret_count.is_variable();
                        if !ret_count.is_variable() {
                            self.stack.resize(*base + *stack_size, Value::Nil);
                        }
                    }
                    Some(LuaReturn::Meta(meta_ret)) => {
                        let meta_val = self.stack.get(bottom).copied().unwrap_or_default();
                        self.stack.truncate(bottom);
                        self.stack.resize(*base + *stack_size, Value::Nil);
                        *is_variable = false;
                        match meta_ret {
                            MetaReturn::None => {}
                            MetaReturn::Register(reg) => {
                                self.stack[*base + reg.0 as usize] = meta_val;
                            }
                            MetaReturn::SkipIf(skip_if) => {
                                if meta_val.to_bool() == skip_if {
                                    *pc += 1;
                                }
                            }
                        }
                    }
                    Some(LuaReturn::Close) => self.stack.truncate(bottom),
                    Some(LuaReturn::Tail) => unreachable!(),
                    None => panic!("no expected return set for returned to lua frame"),
                }
            }
            None => {
                self.frames.push(Frame::Result { bottom });
            }
            _ => panic!("return frame must be sequence or lua frame"),
        }
    }

    pub(super) fn take_result(
        &mut self,
    ) -> Result<impl Iterator<Item = Value<'gc>> + '_, Error<'gc>> {
        match self.frames.pop() {
            Some(Frame::Result { bottom }) => Ok(self.stack.drain(bottom..)),
            Some(Frame::Error(err)) => {
                assert!(self.stack.is_empty());
                assert!(self.frames.is_empty());
                assert!(self.open_upvalues.is_empty());
                self.is_error_handled = false;
                self.error = Some(err.clone());
                Err(err)
            }
            _ => panic!("no results available to take"),
        }
    }

    #[inline]
    pub(super) fn close_upvalues(&mut self, mc: &Mutation<'gc>, bottom: usize) {
        // They are sorted, so it is enough to look at the last one.
        if let Some(&last) = self.open_upvalues.last() {
            if open_upvalue_ind(last) >= bottom {
                self.close_open_upvalues(mc, bottom);
            }
        }
    }

    fn close_open_upvalues(&mut self, mc: &Mutation<'gc>, bottom: usize) {
        let start = match self
            .open_upvalues
            .binary_search_by(|&u| open_upvalue_ind(u).cmp(&bottom))
        {
            Ok(i) => i,
            Err(i) => i,
        };

        let this_ptr = self as *mut _;
        for &upval in &self.open_upvalues[start..] {
            match upval.get() {
                UpValueState::Open(open_upvalue) => {
                    debug_assert!(open_upvalue.thread.upgrade(mc).unwrap().as_ptr() == this_ptr);
                    upval.set(
                        mc,
                        UpValueState::Closed(
                            self.stack
                                .get(open_upvalue.stack_index)
                                .copied()
                                .unwrap_or_default(),
                        ),
                    );
                }
                UpValueState::Closed(_) => panic!("upvalue is not open"),
            }
        }

        self.open_upvalues.truncate(start);
    }

    pub(super) fn reset(&mut self, mc: &Mutation<'gc>) {
        self.close_upvalues(mc, 0);
        assert!(self.open_upvalues.is_empty());
        self.stack.clear();
        self.frames.clear();
        self.to_close.clear();
        self.is_error_handled = false;
        self.is_callback_error = false;
        self.error = None;
        self.is_closing = false;
    }

    /// Remove the last variable that has to be closed, if it is at or after the given stack index.
    pub(super) fn pop_to_close(&mut self, bottom: usize) -> Option<Value<'gc>> {
        let index = self.to_close.last().copied().filter(|&i| i >= bottom)?;
        self.to_close.pop();
        Some(self.stack.get(index).copied().unwrap_or_default())
    }

    fn resurrect_live_upvalues(&self, fc: &Finalization<'gc>) -> bool {
        let mut resurrected = false;
        for &upval in &self.open_upvalues {
            if !Gc::is_dead(fc, UpValue::into_inner(upval)) {
                match upval.get() {
                    UpValueState::Open(open_upvalue) => {
                        let value = self.stack.get(open_upvalue.stack_index);
                        resurrected |= value.is_some_and(|v| v.resurrect(fc));
                    }
                    UpValueState::Closed(_) => panic!("upvalue is not open"),
                }
            }
        }
        resurrected
    }

    /// Call the `__gc` metamethod of an object before continuing with a Lua function, if there is any.
    pub(super) fn call_finalizer(&mut self, ctx: Context<'gc>) {
        // Registers can't be accessed while there are variable values.
        let Some(Frame::Lua {
            is_variable: false, ..
        }) = self.frames.last()
        else {
            return;
        };
        let Some((table, function)) = ctx.finalizers().pop_pending(ctx) else {
            return;
        };
        // If there is not enough memory for it then it is never called.
        if self.reserve_call(&ctx, function, 1).is_err() {
            return;
        }
        if let Some(Frame::Lua {
            expected_return, ..
        }) = self.frames.last_mut()
        {
            *expected_return = Some(LuaReturn::Meta(MetaReturn::None));
        }
        let bottom = self.stack.len();
        self.stack.push(table.into());
        self.frames.push(Frame::Sequence {
            bottom,
            sequence: ctx.finalizers().run_sequence(&ctx),
            pending_error: None,
        });
        self.push_call(bottom, function);
    }
}

/// What a callback has returned, for everything that has to be done by the `Executor`.
pub(super) struct CallbackResult<'gc> {
    pub(super) bottom: usize,
    pub(super) callback: Callback<'gc>,
    pub(super) result: Result<CallbackReturn<'gc>, Error<'gc>>,
}

pub(super) struct LuaFrame<'gc, 'a> {
    pub(super) thread: Thread<'gc>,
    pub(super) state: &'a mut ThreadState<'gc>,
    pub(super) fuel: &'a mut Fuel,
    pub(super) executor: Executor<'gc>,
    pub(super) threads: &'a [Thread<'gc>],
    /// See `ThreadState::reserve_callback`.
    pub(super) probed_usage: &'a mut usize,
    /// Set when the VM has to stop because of a callback.
    pub(super) called: &'a mut Option<CallbackResult<'gc>>,
}

/// What the VM has to do after calling a function.
#[derive(Copy, Clone, Eq, PartialEq)]
pub(super) enum AfterCall {
    /// Continue with the top frame.
    Continue,
    /// Return to the `Executor`.
    Stop,
}

impl<'gc, 'a> LuaFrame<'gc, 'a> {
    const FUEL_PER_CALL: i32 = 4;
    const FUEL_PER_ITEM: i32 = 1;

    /// Returns the active closure and the registers, or `None` if the top frame is not a Lua frame.
    #[inline(always)]
    pub(super) fn enter<'b>(&'b mut self) -> Option<(Closure<'gc>, LuaRegisters<'gc, 'b>)> {
        match self.state.frames.last_mut() {
            Some(Frame::Lua {
                base, pc, closure, ..
            }) => {
                let (upper_stack, stack_frame) = self.state.stack[..].split_at_mut(*base);
                let registers = LuaRegisters {
                    pc,
                    stack_frame,
                    upper_stack,
                    base: *base,
                    open_upvalues: &mut self.state.open_upvalues,
                    thread: self.thread,
                };
                Some((*closure, registers))
            }
            _ => None,
        }
    }

    /// Close the last variable at or after the given register that has to be closed.
    ///
    /// Returns false if there is none. Otherwise this calls its `__close` metamethod, and the current
    /// instruction will be executed again after it has returned.
    #[inline]
    pub(super) fn close_variable(
        &mut self,
        ctx: Context<'gc>,
        first: RegisterIndex,
    ) -> Result<bool, VMError> {
        // This is checked for every function call.
        if self.state.to_close.is_empty() {
            return Ok(false);
        }
        let bottom = self.state.register_index(first);
        let Some(index) = self.state.to_close.last().copied().filter(|&i| i >= bottom) else {
            return Ok(false);
        };
        let value = self.state.stack.get(index).copied().unwrap_or_default();
        let function = meta_ops::close(ctx, value);
        if let Ok(function) = function {
            // Nothing can be modified before this, as this instruction may be executed again.
            self.state.reserve_call(&ctx, function, 2)?;
        }
        self.state.to_close.pop();
        let function = function?;

        let Some(Frame::Lua {
            expected_return,
            pc,
            ..
        }) = self.state.frames.last_mut()
        else {
            panic!("top frame is not lua frame");
        };
        *expected_return = Some(LuaReturn::Close);
        *pc -= 1;
        self.fuel.consume(Self::FUEL_PER_CALL);

        let top = self.state.stack.len();
        self.state.stack.extend_from_slice(&[value, Value::Nil]);
        self.state.push_call(top, function);
        Ok(true)
    }

    /// Close the variable in the given register when it goes out of scope.
    pub(super) fn mark_to_close(
        &mut self,
        ctx: Context<'gc>,
        reg: RegisterIndex,
        name: ConstantIndex16,
    ) -> Result<(), VMError> {
        let index = self.state.register_index(reg);
        let value = self.state.stack[index];
        if value.to_bool() {
            if !meta_ops::is_closable(ctx, value) {
                return Err(VMError::NotClosable(name.0));
            }
            allocator_api::try_reserve(&mut self.state.to_close, 1)?;
            // The compiler always creates these in ascending order. Other bytecode may not, then some of
            // them are closed early.
            while self.state.to_close.last().is_some_and(|&i| i >= index) {
                self.state.to_close.pop();
            }
            self.state.to_close.push(index);
        }
        Ok(())
    }

    /// returns a view of the Lua frame's registers
    pub(super) fn registers<'b>(&'b mut self) -> LuaRegisters<'gc, 'b> {
        match self.enter() {
            Some((_, registers)) => registers,
            None => panic!("top frame is not lua frame"),
        }
    }

    /// Place the current frame's varargs at the given register, expecting the given count
    pub(super) fn varargs(&mut self, dest: RegisterIndex, count: VarCount) -> Result<(), VMError> {
        let Some(Frame::Lua {
            bottom,
            base,
            is_variable,
            ..
        }) = self.state.frames.last_mut()
        else {
            panic!("top frame is not lua frame");
        };

        if *is_variable {
            return Err(VMError::ExpectedVariableStack(false));
        }

        self.fuel.consume(Self::FUEL_PER_CALL);

        let varargs_start = *bottom;
        let varargs_len = *base - varargs_start;

        let dest = *base + dest.0 as usize;
        if let Some(count) = count.to_constant() {
            let count = count as usize;
            self.fuel.consume(count_fuel(Self::FUEL_PER_ITEM, count));

            if count <= varargs_len {
                self.state
                    .stack
                    .copy_within(varargs_start..varargs_start + count, dest);
            } else {
                self.state
                    .stack
                    .copy_within(varargs_start..varargs_start + varargs_len, dest);
                self.state.stack[dest + varargs_len..dest + count].fill(Value::Nil);
            }
        } else {
            self.fuel
                .consume(count_fuel(Self::FUEL_PER_ITEM, varargs_len));

            allocator_api::try_reserve(&mut self.state.stack, varargs_len)?;
            *is_variable = true;
            self.state.stack.truncate(dest);
            self.state
                .stack
                .extend_from_within(varargs_start..varargs_start + varargs_len);
        }

        Ok(())
    }

    /// Set elements of a table as a group according to the `SetList` opcode protocol.
    ///
    /// Expects a table at register `table_base`, the current table index at `table_base + 1`, and
    /// `count` elements following this.
    pub(super) fn set_table_list(
        &mut self,
        mc: &Mutation<'gc>,
        table_base: RegisterIndex,
        count: VarCount,
    ) -> Result<(), VMError> {
        let Some(&mut Frame::Lua {
            base,
            ref mut is_variable,
            stack_size,
            ..
        }) = self.state.frames.last_mut()
        else {
            panic!("top frame is not lua frame");
        };

        if count.is_variable() != *is_variable {
            return Err(VMError::ExpectedVariableStack(count.is_variable()));
        }

        self.fuel.consume(Self::FUEL_PER_CALL);

        let table_ind = base + table_base.0 as usize;
        let start_ind = table_ind + 1;

        let table = self.state.stack[table_ind];
        let start = self.state.stack[start_ind];

        let (Value::Table(table), Value::Integer(mut start)) = (table, start) else {
            return Err(VMError::BadSetList(table.type_name(), start.type_name()));
        };

        let set_count = count
            .to_constant()
            .map(|c| c as usize)
            .unwrap_or(self.state.stack.len() - table_ind - 2);

        self.fuel
            .consume(count_fuel(Self::FUEL_PER_ITEM, set_count));
        for i in 0..set_count {
            if let Some(inc) = start.checked_add(1) {
                start = inc;
                match table.set_raw(mc, inc.into(), self.state.stack[table_ind + 2 + i]) {
                    Ok(_) => {}
                    // Running this again will set the same values.
                    Err(TableError::OutOfMemory(err)) => return Err(err.into()),
                    Err(TableError::InvalidKey(_)) => unreachable!(),
                }
            } else {
                break;
            }
        }

        self.state.stack[start_ind] = Value::Integer(start);

        if count.is_variable() {
            self.state.stack.resize(base + stack_size, Value::Nil);
            *is_variable = false;
        }

        Ok(())
    }

    /// Call the function at the given register with the given arguments. On return, results will be
    /// placed starting at the function register.
    ///
    /// Callbacks are called immediately, if there is enough memory.
    pub(super) fn call_function(
        &mut self,
        ctx: Context<'gc>,
        func: RegisterIndex,
        args: VarCount,
        returns: VarCount,
    ) -> Result<AfterCall, VMError> {
        if self.call_closure(ctx, func, args, returns)? {
            return Ok(AfterCall::Continue);
        }

        // Nothing can be modified before this, as this instruction may be executed again.
        let function = self.state.stack[self.state.register_index(func)];
        if let Value::Function(Function::Callback(callback)) = function {
            if self.state.reserve_callback(ctx, self.probed_usage).is_ok() {
                return self.call_callback(ctx, callback, func, args, returns);
            }
            // Otherwise the `Executor` tries this again after collecting garbage.
        }
        let call = meta_ops::call(ctx, function)?;
        self.state.reserve_call(&ctx, call, 0)?;

        let Some(Frame::Lua {
            expected_return,
            is_variable,
            base,
            ..
        }) = self.state.frames.last_mut()
        else {
            panic!("top frame is not lua frame");
        };

        if *is_variable != args.is_variable() {
            return Err(VMError::ExpectedVariableStack(args.is_variable()));
        }

        self.fuel.consume(Self::FUEL_PER_CALL);

        let function_index = *base + func.0 as usize;
        let arg_count = args
            .to_constant()
            .map(|c| c as usize)
            .unwrap_or(self.state.stack.len() - function_index - 1);

        *expected_return = Some(LuaReturn::Normal(returns));

        self.fuel
            .consume(count_fuel(Self::FUEL_PER_ITEM, arg_count));

        // Move the arguments to the place of the function
        self.state.stack.copy_within(
            function_index + 1..function_index + 1 + arg_count,
            function_index,
        );
        self.state.stack.truncate(function_index + arg_count);

        self.state.push_call(function_index, call);

        Ok(AfterCall::Continue)
    }

    /// Call a callback without a new frame, after `reserve_callback`.
    ///
    /// If it returns normally then this does the same as `ThreadState::return_to`. Everything else is left
    /// to the `Executor`, for which it makes no difference that there was no frame.
    fn call_callback(
        &mut self,
        ctx: Context<'gc>,
        callback: Callback<'gc>,
        func: RegisterIndex,
        args: VarCount,
        returns: VarCount,
    ) -> Result<AfterCall, VMError> {
        let state = &mut *self.state;
        let Some(Frame::Lua {
            expected_return,
            is_variable,
            base,
            stack_size,
            ..
        }) = state.frames.last_mut()
        else {
            panic!("top frame is not lua frame");
        };
        if *is_variable != args.is_variable() {
            return Err(VMError::ExpectedVariableStack(args.is_variable()));
        }
        *expected_return = Some(LuaReturn::Normal(returns));

        let bottom = *base + func.0 as usize;
        let stack_end = *base + *stack_size;
        let arg_count = match args.to_constant() {
            Some(count) => count as usize,
            None => state.stack.len() - bottom - 1,
        };

        // The same amount as for a callback that is called by the `Executor`, which needs two steps.
        self.fuel.consume(
            Self::FUEL_PER_CALL + Executor::FUEL_PER_CALLBACK + 2 * Executor::FUEL_PER_STEP,
        );
        self.fuel
            .consume(count_fuel(Self::FUEL_PER_ITEM, arg_count));

        // Move the arguments to the place of the function
        move_down(&mut state.stack, bottom + 1, bottom, arg_count);
        state.stack.truncate(bottom + arg_count);

        let result = callback.call(
            ctx,
            Execution {
                executor: self.executor,
                fuel: self.fuel,
                threads: self.threads,
                upper_frames: &state.frames,
            },
            Stack::new(&mut state.stack, bottom),
        );
        if !matches!(result, Ok(CallbackReturn::Return)) {
            *self.called = Some(CallbackResult {
                bottom,
                callback,
                result,
            });
            return Ok(AfterCall::Stop);
        }

        if let Some(Frame::Lua {
            expected_return,
            is_variable,
            ..
        }) = state.frames.last_mut()
        {
            *expected_return = None;
            *is_variable = returns.is_variable();
        }
        if let Some(count) = returns.to_constant() {
            state.stack.truncate(bottom + count as usize);
            state.stack.resize(stack_end, Value::Nil);
        }
        ctx.progress();
        // The callback can also request to stop.
        Ok(if self.fuel.should_continue() {
            AfterCall::Continue
        } else {
            AfterCall::Stop
        })
    }

    /// The most common case of `call_function`: a Lua function that is called with a constant number of
    /// arguments, and not more than it has parameters. Returns false if this is something else.
    #[inline]
    fn call_closure(
        &mut self,
        ctx: Context<'gc>,
        func: RegisterIndex,
        args: VarCount,
        returns: VarCount,
    ) -> Result<bool, VMError> {
        let state = &mut *self.state;
        let Some(&mut Frame::Lua {
            base,
            is_variable: false,
            ..
        }) = state.frames.last_mut()
        else {
            return Ok(false);
        };
        let bottom = base + func.0 as usize;
        let (Value::Function(Function::Closure(closure)), Some(arg_count)) =
            (state.stack[bottom], args.to_constant())
        else {
            return Ok(false);
        };
        let proto = closure.prototype();
        if arg_count > proto.fixed_params {
            return Ok(false);
        }
        let arg_count = arg_count as usize;
        let stack_size = proto.stack_size as usize;
        // The bytecode verifier checks this
        let end = bottom + stack_size.max(arg_count);

        // Nothing can be modified before this, as this instruction may be executed again.
        ctx.ensure_headroom()?;
        state.reserve_frames()?;
        state.reserve_stack(stack_size)?;

        if let Some(Frame::Lua {
            expected_return, ..
        }) = state.frames.last_mut()
        {
            *expected_return = Some(LuaReturn::Normal(returns));
        }
        self.fuel
            .consume(Self::FUEL_PER_CALL + Self::FUEL_PER_ITEM * arg_count as i32);

        // Move the arguments to the place of the function
        move_down(&mut state.stack, bottom + 1, bottom, arg_count);
        if state.stack.len() >= end {
            state.stack.truncate(end);
            state.stack[bottom + arg_count..].fill(Value::Nil);
        } else {
            state.stack[bottom + arg_count..].fill(Value::Nil);
            state.stack.resize(end, Value::Nil);
        }
        state.push_reserved_frame(Frame::Lua {
            bottom,
            closure,
            base: bottom,
            is_variable: false,
            is_tail_call: false,
            pc: 0,
            stack_size,
            expected_return: None,
        });
        Ok(true)
    }

    /// The most common case of `return_upper`: a constant number of values is returned to a Lua function
    /// that expects a constant number of them. Returns false if this is something else.
    #[inline]
    fn return_to_closure(
        &mut self,
        mc: &Mutation<'gc>,
        start: RegisterIndex,
        count: VarCount,
    ) -> bool {
        let state = &mut *self.state;
        let [.., Frame::Lua {
            expected_return,
            base: upper_base,
            stack_size: upper_stack_size,
            is_variable: upper_is_variable,
            ..
        }, Frame::Lua {
            bottom,
            base,
            is_variable: false,
            ..
        }] = &mut state.frames[..]
        else {
            return false;
        };
        let (Some(LuaReturn::Normal(expected)), Some(count)) =
            (*expected_return, count.to_constant())
        else {
            return false;
        };
        let Some(expected) = expected.to_constant() else {
            return false;
        };
        let (count, expected) = (count as usize, expected as usize);
        let (bottom, start) = (*bottom, *base + start.0 as usize);
        let upper_end = *upper_base + *upper_stack_size;
        *expected_return = None;
        *upper_is_variable = false;

        self.fuel
            .consume(Self::FUEL_PER_CALL + Self::FUEL_PER_ITEM * count as i32);
        state.close_upvalues(mc, bottom);
        // This is a Lua frame, so there is nothing to drop.
        mem::forget(state.frames.pop());

        let copied = count.min(expected);
        move_down(&mut state.stack, start, bottom, copied);
        let unused = bottom + copied;
        if state.stack.len() >= upper_end {
            state.stack.truncate(upper_end);
            if let Some(unused) = state.stack.get_mut(unused..) {
                unused.fill(Value::Nil);
            }
        } else {
            state.stack[unused..].fill(Value::Nil);
            state.stack.resize(upper_end, Value::Nil);
        }
        true
    }

    /// Calls the function at the given index with a constant number of arguments without
    /// invalidating the function, its arguments, and the next register after them. Returns are placed after
    /// those, and all registers past this are invalidated as normal.
    pub(super) fn call_function_keep(
        &mut self,
        ctx: Context<'gc>,
        func: RegisterIndex,
        arg_count: u8,
        returns: VarCount,
    ) -> Result<(), VMError> {
        // Nothing can be modified before this, as this instruction may be executed again.
        let call = meta_ops::call(ctx, self.state.stack[self.state.register_index(func)])?;
        self.state.reserve_call(&ctx, call, arg_count as usize)?;

        let Some(Frame::Lua {
            expected_return,
            is_variable,
            base,
            ..
        }) = self.state.frames.last_mut()
        else {
            panic!("top frame is not lua frame");
        };

        if *is_variable {
            return Err(VMError::ExpectedVariableStack(false));
        }

        self.fuel.consume(Self::FUEL_PER_CALL);

        let arg_count = arg_count as usize;

        let function_index = *base + func.0 as usize;
        // This is followed by the value that is closed at the end of the loop.
        let args_end = function_index + 1 + arg_count;
        let top = args_end + 1;

        *expected_return = Some(LuaReturn::Normal(returns));

        self.fuel
            .consume(count_fuel(Self::FUEL_PER_ITEM, arg_count));

        self.state.stack.truncate(top);
        self.state
            .stack
            .extend_from_within(function_index + 1..args_end);

        self.state.push_call(top, call);

        Ok(())
    }

    /// Calls an externally defined function in a completely non-destructive way in a new frame, and
    /// places an optional single result of this function call at the given register.
    ///
    /// Nothing at all in the frame is invalidated, other than optionally placing the return value.
    pub(super) fn call_meta_function(
        &mut self,
        ctx: Context<'gc>,
        func: Function<'gc>,
        args: &[Value<'gc>],
        meta_ret: MetaReturn,
    ) -> Result<(), VMError> {
        self.state.reserve_call(&ctx, func, args.len())?;

        let Some(Frame::Lua {
            expected_return,
            is_variable,
            base,
            stack_size,
            ..
        }) = self.state.frames.last_mut()
        else {
            panic!("top frame is not lua frame");
        };

        if *is_variable {
            return Err(VMError::ExpectedVariableStack(false));
        }

        self.fuel.consume(Self::FUEL_PER_CALL);

        let top = self.state.stack.len();
        debug_assert_eq!(top, *base + *stack_size);

        *expected_return = Some(LuaReturn::Meta(meta_ret));

        self.fuel
            .consume(count_fuel(Self::FUEL_PER_ITEM, args.len()));

        self.state.stack.extend_from_slice(args);

        self.state.push_call(top, func);

        Ok(())
    }

    /// Tail-call the function at the given register with the given arguments. Pops the current Lua
    /// frame, pushing a new frame for the given function.
    pub(super) fn tail_call_function(
        &mut self,
        ctx: Context<'gc>,
        func: RegisterIndex,
        args: VarCount,
    ) -> Result<(), VMError> {
        // Nothing can be modified before this, as this instruction may be executed again.
        let value = self.state.stack[self.state.register_index(func)];
        let call = meta_ops::call(ctx, value)?;
        if self
            .state
            .to_close
            .last()
            .is_some_and(|&i| i >= self.state.register_index(RegisterIndex(0)))
        {
            // The compiler does not create this.
            return Err(VMError::CloseInTailCall);
        }
        self.state.reserve_call(&ctx, call, 0)?;

        let Some(&mut Frame::Lua {
            bottom,
            base,
            is_variable,
            ref mut expected_return,
            ..
        }) = self.state.frames.last_mut()
        else {
            panic!("top frame is not lua frame");
        };

        if is_variable != args.is_variable() {
            return Err(VMError::ExpectedVariableStack(args.is_variable()));
        }

        self.fuel.consume(Self::FUEL_PER_CALL);

        let function_index = base + func.0 as usize;
        let arg_count = args
            .to_constant()
            .map(|c| c as usize)
            .unwrap_or(self.state.stack.len() - function_index - 1);

        // Callbacks don't need a frame that could be reused, so keep the current one for error messages. The
        // callback for a `__call` metamethod calls another function, and must not use any stack space.
        let keep_frame = matches!(value, Value::Function(Function::Callback(_)));
        if keep_frame {
            *expected_return = Some(LuaReturn::Tail);
        }

        self.state.close_upvalues(&ctx, bottom);
        if keep_frame {
            self.fuel
                .consume(count_fuel(Self::FUEL_PER_ITEM, arg_count));
            self.state.stack.truncate(function_index + 1 + arg_count);
            self.state.push_call(function_index + 1, call);
            return Ok(());
        }
        self.state.frames.pop();

        self.fuel
            .consume(count_fuel(Self::FUEL_PER_ITEM, arg_count));

        self.state
            .stack
            .copy_within(function_index + 1..function_index + 1 + arg_count, bottom);
        self.state.stack.truncate(bottom + arg_count);

        self.state.push_call(bottom, call);
        if let Some(Frame::Lua { is_tail_call, .. }) = self.state.frames.last_mut() {
            *is_tail_call = true;
        }

        Ok(())
    }

    /// Return to the upper frame with results starting at the given register index.
    pub(super) fn return_upper(
        &mut self,
        mc: &Mutation<'gc>,
        start: RegisterIndex,
        count: VarCount,
    ) -> Result<(), VMError> {
        if self.return_to_closure(mc, start, count) {
            return Ok(());
        }

        let Some(Frame::Lua {
            bottom,
            base,
            is_variable,
            ..
        }) = self.state.frames.pop()
        else {
            panic!("top frame is not lua frame");
        };

        if is_variable != count.is_variable() {
            return Err(VMError::ExpectedVariableStack(count.is_variable()));
        }

        self.fuel.consume(Self::FUEL_PER_CALL);

        self.state.close_upvalues(mc, bottom);

        let start = base + start.0 as usize;
        let count = count
            .to_constant()
            .map(|c| c as usize)
            .unwrap_or(self.state.stack.len() - start);

        self.fuel.consume(count_fuel(Self::FUEL_PER_ITEM, count));

        self.state.stack.copy_within(start..start + count, bottom);
        self.state.stack.truncate(bottom + count);
        self.state.return_to(bottom);

        Ok(())
    }
}

/// Like `copy_within` with `to < from`, but faster for the few values that are normally passed to a function.
#[inline(always)]
fn move_down<'gc>(stack: &mut [Value<'gc>], from: usize, to: usize, count: usize) {
    if count > 8 {
        stack.copy_within(from..from + count, to);
    } else {
        for i in 0..count {
            stack[to + i] = stack[from + i];
        }
    }
}

pub(super) struct LuaRegisters<'gc, 'a> {
    pub pc: &'a mut usize,
    pub stack_frame: &'a mut [Value<'gc>],
    upper_stack: &'a mut [Value<'gc>],
    base: usize,
    open_upvalues: &'a mut vec::Vec<UpValue<'gc>, MetricsAlloc<'gc>>,
    thread: Thread<'gc>,
}

impl<'gc, 'a> LuaRegisters<'gc, 'a> {
    pub(super) fn open_upvalue(&mut self, mc: &Mutation<'gc>, reg: RegisterIndex) -> UpValue<'gc> {
        let ind = self.base + reg.0 as usize;
        match self
            .open_upvalues
            .binary_search_by(|&u| open_upvalue_ind(u).cmp(&ind))
        {
            Ok(i) => self.open_upvalues[i],
            Err(i) => {
                let uv = UpValue::new(
                    mc,
                    UpValueState::Open(OpenUpValue {
                        thread: Gc::downgrade(self.thread.0),
                        stack_index: ind,
                    }),
                );
                self.open_upvalues.insert(i, uv);
                uv
            }
        }
    }

    pub(super) fn get_upvalue(&self, mc: &Mutation<'gc>, upvalue: UpValue<'gc>) -> Value<'gc> {
        match upvalue.get() {
            UpValueState::Open(open_upvalue) => {
                if GcWeak::id(open_upvalue.thread) == Gc::id(self.thread.0) {
                    self.upper_stack
                        .get(open_upvalue.stack_index)
                        .copied()
                        .unwrap_or_default()
                } else {
                    open_upvalue.get(mc)
                }
            }
            UpValueState::Closed(v) => v,
        }
    }

    pub(super) fn set_upvalue(
        &mut self,
        mc: &Mutation<'gc>,
        upvalue: UpValue<'gc>,
        value: Value<'gc>,
    ) {
        match upvalue.get() {
            UpValueState::Open(open_upvalue) => {
                if GcWeak::id(open_upvalue.thread) == Gc::id(self.thread.0) {
                    if let Some(register) = self.upper_stack.get_mut(open_upvalue.stack_index) {
                        *register = value;
                    }
                } else {
                    open_upvalue.set(mc, value);
                }
            }
            UpValueState::Closed(_) => {
                upvalue.set(mc, UpValueState::Closed(value));
            }
        }
    }

    pub(super) fn close_upvalues(&mut self, mc: &Mutation<'gc>, bottom_register: RegisterIndex) {
        let bottom = self.base + bottom_register.0 as usize;
        let start = match self
            .open_upvalues
            .binary_search_by(|&u| open_upvalue_ind(u).cmp(&bottom))
        {
            Ok(i) => i,
            Err(i) => i,
        };

        for &upval in &self.open_upvalues[start..] {
            match upval.get() {
                UpValueState::Open(open_upvalue) => {
                    assert!(GcWeak::id(open_upvalue.thread) == Gc::id(self.thread.0));
                    upval.set(
                        mc,
                        UpValueState::Closed(if open_upvalue.stack_index < self.base {
                            self.upper_stack[open_upvalue.stack_index]
                        } else {
                            self.stack_frame
                                .get(open_upvalue.stack_index - self.base)
                                .copied()
                                .unwrap_or_default()
                        }),
                    );
                }
                UpValueState::Closed(_) => panic!("upvalue is not open"),
            }
        }

        self.open_upvalues.truncate(start);
    }
}

fn open_upvalue_ind<'gc>(u: UpValue<'gc>) -> usize {
    match u.get() {
        UpValueState::Open(open_upvalue) => open_upvalue.stack_index,
        UpValueState::Closed(_) => panic!("upvalue is not open"),
    }
}
