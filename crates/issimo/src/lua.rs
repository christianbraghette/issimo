use alloc::vec::Vec;
use core::{cell::Cell, future, ops, task::Poll};

use issimo_gc::{
    arena::{CollectionPhase, Root},
    lock::Lock,
    metrics::{MemoryError, Metrics, Pacing},
    Arena, Collect, Gc, Mutation, Rootable,
};

use crate::{
    bytecode::{Bytecode, BytecodeError, Import, MissingImport},
    finalizers::Finalizers,
    meta_ops::MetaMethod,
    stash::{Fetchable, Stashable},
    stdlib::{load_base, load_coroutine, load_math, load_string, load_table, load_utf8},
    string::InternedStringSet,
    thread::BadThreadMode,
    Callback, Closure, Error, ExternError, FromMultiValue, FromValue, Fuel, Interrupt, IntoValue,
    Registry, RuntimeError, Singleton, StashedClosure, StashedExecutor, String, Table, TypeError,
    Value,
};

/// A value representing the main "execution context" of a Lua state.
///
/// It provides access to the table of global variables, the registry, the string interner, and
/// other state that most every piece of running Lua code will need access to.
///
/// It is a cheap, copyable reference type that references internal state variables inside a [`Lua`]
/// instance.
///
/// As a convenience, it also contains the [`issimo_gc::Mutation`] reference provided by `issimo-gc`
/// when mutating a [`issimo_gc::Arena`]. This allows code that uses issimo to accept a single `ctx:
/// Context<'gc>` parameter, rather than having to accept both the issimo `ctx` *and* the usual
/// `mc: &Mutation<'gc>` parameter.
///
/// To access the contained [`Mutation`] context, there is a `Deref` impl on `Context` that derefs
/// to `Mutation` that can be used like so:
///
/// ```
/// # use issimo_gc::Gc;
/// # use issimo::Lua;
/// # let mut lua = Lua::empty();
/// lua.enter(|ctx| {
///     // Create a new `Gc<'gc, i32>` pointer using the `&Mutation` held inside `ctx`
///     let p = Gc::new(&ctx, 13);
/// });
/// ```
#[derive(Copy, Clone)]
pub struct Context<'gc> {
    mutation: &'gc Mutation<'gc>,
    state: &'gc State<'gc>,
}

impl<'gc> Context<'gc> {
    /// Get a reference to [`Mutation`] (the `issimo-gc` mutation handle) out of the `Context`
    /// object.
    ///
    /// This can also be done automatically with `Deref` coercion.
    pub fn mutation(self) -> &'gc Mutation<'gc> {
        self.mutation
    }

    pub fn globals(self) -> Table<'gc> {
        self.state.globals
    }

    pub fn registry(self) -> Registry<'gc> {
        self.state.registry
    }

    pub fn interned_strings(self) -> InternedStringSet<'gc> {
        self.state.strings
    }

    pub fn finalizers(self) -> Finalizers<'gc> {
        self.state.finalizers
    }

    // Calls `ctx.globals().get(key)`
    pub fn get_global<V: FromValue<'gc>>(self, key: &'static str) -> Result<V, TypeError> {
        self.state.globals.get(self, key)
    }

    // Calls `ctx.globals().get_value(key)`
    pub fn get_global_value(self, key: &'static str) -> Value<'gc> {
        self.state.globals.get_value(self, key)
    }

    // Calls `ctx.globals().set_field(key, value)`
    pub fn set_global<V: IntoValue<'gc>>(self, key: &'static str, value: V) -> Value<'gc> {
        self.state.globals.set_field(self, key, value)
    }

    /// Calls `ctx.registry().singleton::<S>(ctx)`.
    pub fn singleton<S>(self) -> &'gc Root<'gc, S>
    where
        S: for<'a> Rootable<'a> + 'static,
        Root<'gc, S>: Sized + Singleton<'gc> + Collect,
    {
        self.state.registry.singleton::<S>(self)
    }

    /// The strings `"__index"` and `"__newindex"`, which are used far more often than any others.
    #[inline]
    pub(crate) fn index_names(self) -> [String<'gc>; 2] {
        *self.state.index_names
    }

    pub(crate) fn iterators(self) -> Iterators<'gc> {
        self.state.iterators.get()
    }

    pub(crate) fn set_iterators(self, iterators: Iterators<'gc>) {
        self.state.iterators.set(&self, iterators);
    }

    /// The metatable of all strings, which makes it possible to call methods like `s:len()`.
    pub fn string_metatable(self) -> Option<Table<'gc>> {
        self.state.string_metatable.get()
    }

    pub fn set_string_metatable(self, metatable: Option<Table<'gc>>) {
        self.state.string_metatable.set(&self, metatable);
    }

    /// Calls `ctx.registry().stash(ctx, s)`.
    pub fn stash<S: Stashable<'gc>>(self, s: S) -> S::Stashed {
        self.state.registry.stash(&self, s)
    }

    /// Calls `ctx.registry().fetch(f)`.
    pub fn fetch<F: Fetchable>(self, f: &F) -> F::Fetched<'gc> {
        self.state.registry.fetch(f)
    }

    /// Calls `ctx.interned_strings().intern(&ctx, s)`.
    pub fn intern(self, s: &[u8]) -> String<'gc> {
        self.state.strings.intern(&self, s)
    }

    /// Calls `ctx.interned_strings().build(&ctx, len, write)`.
    pub fn build_string(self, len: usize, write: impl FnOnce(&mut [u8])) -> String<'gc> {
        self.state.strings.build(&self, len, write)
    }

    /// Calls `ctx.interned_strings().try_build(&ctx, len, write)`.
    pub fn try_build_string(
        self,
        len: usize,
        write: impl FnOnce(&mut [u8]),
    ) -> Result<String<'gc>, MemoryError> {
        self.state.strings.try_build(&self, len, write)
    }

    /// Called when there is not enough memory for an operation that can be repeated.
    ///
    /// Returns false if this has to be reported as an error. If it returns true, then the operation
    /// must be repeated after returning from the current call to `Lua::enter`, which will do a full
    /// garbage collection.
    pub(crate) fn should_retry_allocation(self) -> bool {
        let metrics = self.metrics();
        let retry = match self.state.memory_state.get() {
            MemoryState::Normal => true,
            MemoryState::Retrying => false,
            // Everything that is still allocated after a collection is in use, so another one is only
            // useful if there is a significant amount of new garbage.
            MemoryState::Released => {
                metrics.allocated_since_collection() > metrics.memory_usage() / 32 + 256
            }
        };
        if retry {
            metrics.out_of_memory();
            self.state.memory_state.set(MemoryState::Retrying);
        }
        retry
    }

    /// Called whenever some progress has been made, after which any object may have become garbage.
    pub(crate) fn progress(self) {
        if self.state.memory_state.get() == MemoryState::Released {
            self.state.memory_state.set(MemoryState::Normal);
        }
    }

    /// Returns an error which can be raised without allocating any memory.
    pub(crate) fn memory_error(self) -> Error<'gc> {
        Error::Runtime((*self.state.memory_error).clone())
    }

    /// The value set by [`Lua::set_max_nesting`].
    #[cfg(feature = "compiler")]
    pub fn max_nesting(self) -> usize {
        self.state.max_nesting.get()
    }

    /// Calls `ctx.interned_strings().intern_static(&ctx, s)`.
    pub fn intern_static(self, s: &'static [u8]) -> String<'gc> {
        self.state.strings.intern_static(&self, s)
    }
}

impl<'gc> ops::Deref for Context<'gc> {
    type Target = Mutation<'gc>;

    fn deref(&self) -> &Self::Target {
        self.mutation
    }
}

/// A Lua execution environment.
///
/// This is the top-level `issimo` type. In order to load and call any Lua code, the first step is
/// to create a `Lua` instance.
pub struct Lua {
    arena: Arena<Rootable![State<'_>]>,
}

impl Default for Lua {
    fn default() -> Self {
        Lua::core()
    }
}

impl Lua {
    /// Create a new `Lua` instance with no parts of the stdlib loaded.
    pub fn empty() -> Self {
        Lua {
            arena: Arena::<Rootable![State<'_>]>::new(|mc| State::new(mc)),
        }
    }

    /// Create a new `Lua` instance with the core stdlib loaded.
    pub fn core() -> Self {
        let mut lua = Self::empty();
        lua.load_core();
        lua
    }

    /// Load the core parts of the stdlib that do not allow performing any I/O.
    ///
    /// Calls:
    ///   - `load_base`
    ///   - `load_coroutine`
    ///   - `load_math`
    ///   - `load_string`
    ///   - `load_table`
    ///   - `load_utf8`
    ///
    /// To make the firmware smaller, call only some of these functions, see [`stdlib`](crate::stdlib).
    pub fn load_core(&mut self) {
        self.enter(|ctx| {
            load_base(ctx);
            load_coroutine(ctx);
            load_math(ctx);
            load_string(ctx);
            load_table(ctx);
            load_utf8(ctx);
        })
    }

    /// Load only the `print` function, which will call the provided function with everything that has
    /// to be printed. On embedded systems, this will usually write to a serial port.
    pub fn load_print(&mut self, write: impl Fn(&[u8]) + 'static) {
        self.enter(|ctx| {
            crate::stdlib::load_print(ctx, write);
        })
    }

    /// Load the `require` function and `package.loaded`, so that scripts can use modules by their name.
    ///
    /// The provided function returns the bytecode of the module with the given name, or `None` if there is
    /// no such module, or if scripts must not use it. A name can be any string, but it should be unique, like
    /// `com.acme.bme280`. The bytecode has the same requirements as for [`Lua::load_bytecode`].
    ///
    /// Every module runs only once, with its name as the argument. `require` then always returns the same
    /// result, until it is removed from `package.loaded`. Modules that are written in Rust can be added to this
    /// table. Call this after loading the stdlib, which is then also available with `require`.
    pub fn load_require(&mut self, find: impl Fn(&str) -> Option<&'static [u8]> + 'static) {
        self.enter(|ctx| {
            crate::stdlib::load_require(ctx, find);
        })
    }

    /// Check if something that a script needs is available, without running any Lua code.
    ///
    /// Use this with [`Bytecode::imports`](crate::bytecode::Bytecode::imports) when installing a script, with a
    /// `Lua` instance that has the same functions as the one which is going to run it. For a module, this calls
    /// the function given to [`Lua::load_require`]. The module can have other imports, use
    /// [`Lua::missing_imports`] to check all of them. Fields of tables with a metatable are always available, as it may create them.
    pub fn has_import(&mut self, import: Import) -> bool {
        self.enter(|ctx| crate::stdlib::has_import(ctx, import))
    }

    /// Find everything that a script needs but is not available, without running any Lua code.
    ///
    /// This also checks all modules that it needs, the modules that they need, and so on. Their bytecode is
    /// provided by the function given to [`Lua::load_require`], and is verified. If the result is empty, the
    /// script can be installed. Otherwise install the missing modules and call this again, as they can need
    /// other ones.
    ///
    /// Globals that are created by one script or module and used by another one are reported as missing. Modules
    /// should return their functions instead. See [`Import`] for what else is not known before running a script.
    pub fn missing_imports<'a>(&mut self, script: Bytecode<'a>) -> Vec<MissingImport<'a>> {
        self.enter(|ctx| crate::stdlib::missing_imports(ctx, script))
    }

    /// Size of all memory used by this Lua context.
    ///
    /// This is equivalent to `self.gc_metrics().total_allocation()`. This counts all `Gc` allocated
    /// memory and also all data Lua datastructures held inside `Gc`, as they are tracked as
    /// "external allocations" in `issimo-gc`.
    pub fn total_memory(&self) -> usize {
        self.gc_metrics().total_allocation()
    }

    /// The memory that has been requested from the global allocator to store garbage collected objects,
    /// including the free space inside of it.
    ///
    /// This does not include individually allocated large objects, or any memory that is owned by the
    /// stacks of Lua threads.
    pub fn reserved_memory(&self) -> usize {
        self.arena.reserved_memory()
    }

    /// The memory requested from the global allocator by this Lua context, including free space in
    /// the garbage collected heap.
    pub fn memory_usage(&self) -> usize {
        self.gc_metrics().memory_usage()
    }

    /// Set the maximum value of [`Lua::memory_usage`].
    ///
    /// When a script needs more memory than this, there is first a full garbage collection. If this
    /// is not enough then it fails with the error `"not enough memory"`, which can be caught by
    /// `pcall`. Without any limit, the same happens when the global allocator fails.
    ///
    /// This does not apply to small allocations, and to the ones done by Rust code with methods that
    /// can't return an error. There should always be a few KB of memory available beyond the limit.
    pub fn set_memory_limit(&mut self, limit: Option<usize>) {
        self.gc_metrics().set_memory_limit(limit);
    }

    /// Set how deeply the source code of a script can be nested.
    ///
    /// Running Lua code does not use the native stack for nested calls, but compiling it does. To not
    /// overflow the stack, scripts which are nested more than this can't be compiled. This is a normal
    /// error, see [`ParseErrorKind::NestingLimit`](crate::compiler::ParseErrorKind::NestingLimit).
    ///
    /// Every block, statement, expression, table constructor, and list of arguments that contains some
    /// part of the code counts as one level. The same applies to each operator, field access, or call in
    /// an expression like `a + b + c` or `a.b.c`, so this also limits the length of those.
    ///
    /// On an ESP32, with optimizations, compiling requires about 4KB of stack space, and up to 720
    /// additional bytes for each level. The default is 64, which needs at most 50KB. Use a lower value for
    /// a task with a smaller stack.
    #[cfg(feature = "compiler")]
    pub fn set_max_nesting(&mut self, max_nesting: usize) {
        self.arena
            .mutate(|_, state| state.max_nesting.set(max_nesting));
    }

    /// Set the parameters used to decide when to collect garbage.
    ///
    /// Collecting more often uses more CPU time, but requires less memory.
    pub fn set_gc_pacing(&mut self, pacing: Pacing) {
        self.arena.metrics().set_pacing(pacing);
    }

    /// Finish the current collection cycle completely, calls `issimo_gc::Arena::collect_all()`.
    pub fn gc_collect(&mut self) {
        self.finish_cycle(false);
    }

    /// Release as much memory as possible.
    #[cold]
    fn release_memory(&mut self) {
        if self.arena.collection_phase() != CollectionPhase::Sleeping {
            // This cycle will not free anything that was still in use when it started.
            self.finish_cycle(false);
        }
        self.finish_cycle(true);
        self.arena.metrics().take_memory_pressure();
        self.arena
            .mutate(|_, state| state.memory_state.set(MemoryState::Released));
    }

    fn finish_cycle(&mut self, shrink_threads: bool) {
        if self.arena.collection_phase() != CollectionPhase::Sweeping {
            self.resurrect();
            self.arena.mark_all().unwrap().finalize(|fc, root| {
                root.finalizers.finalize(fc);
                root.strings.finalize(fc);
                if shrink_threads {
                    root.finalizers.shrink_threads(fc);
                }
            });
        }

        self.arena.collect_all();
        assert!(self.arena.collection_phase() == CollectionPhase::Sleeping);
    }

    /// Find all objects that are not reachable, but have to be kept alive for some other reason.
    fn resurrect(&mut self) {
        fn prepare(arena: &mut Arena<Rootable![State<'_>]>) {
            while arena
                .mark_all()
                .unwrap()
                .finalize(|fc, root| root.finalizers.prepare(fc))
            {}
        }

        prepare(&mut self.arena);
        if self
            .arena
            .mark_all()
            .unwrap()
            .finalize(|fc, root| root.finalizers.resurrect_finalized(fc))
        {
            prepare(&mut self.arena);
        }
    }

    pub fn gc_metrics(&self) -> &Metrics {
        self.arena.metrics()
    }

    /// Enter the garbage collection arena and perform some operation.
    ///
    /// In order to interact with Lua or do any useful work with Lua values, you must do so from
    /// *within* the garbage collection arena. All values branded with the `'gc` branding lifetime
    /// must forever live *inside* the arena, and cannot escape it.
    ///
    /// Garbage collection takes place *in-between* calls to `Lua::enter`, no garbage will be
    /// collected concurrently with accessing the arena.
    ///
    /// Automatically triggers garbage collection before returning if the allocation debt is larger
    /// than a small constant.
    pub fn enter<F, T>(&mut self, f: F) -> T
    where
        F: for<'gc> FnOnce(Context<'gc>) -> T,
    {
        const COLLECTOR_GRANULARITY: usize = 256 * core::mem::size_of::<usize>() / 2;

        let r = self.arena.mutate(move |mc, state| f(state.ctx(mc)));

        let metrics = self.arena.metrics();
        // As the limit gets closer, allow for less and less garbage. Not everything is able to wait for
        // a collection when there is no more memory.
        let is_near_limit = metrics.memory_limit().is_some_and(|limit| {
            metrics.memory_usage() > limit - limit / 4
                && metrics.allocated_since_collection() > limit / 16
        });
        if metrics.take_memory_pressure() || is_near_limit {
            self.release_memory();
            return r;
        }

        if self.arena.metrics().allocation_debt() > COLLECTOR_GRANULARITY {
            if self.arena.collection_phase() == CollectionPhase::Sweeping {
                self.arena.collect_debt();
            } else {
                if self.arena.mark_debt().is_some() {
                    self.resurrect();
                    self.arena.mark_all().unwrap().finalize(|fc, root| {
                        root.finalizers.finalize(fc);
                        root.strings.finalize(fc);
                    });
                    // Immediately transition to `CollectionPhase::Sweeping`.
                    self.arena.mark_all().unwrap().start_sweeping();
                }
            }
        }
        r
    }

    /// A version of `Lua::enter` that expects failure and automatically converts [`Error`] into
    /// [`ExternError`], allowing the error type to escape the arena.
    pub fn try_enter<F, R>(&mut self, f: F) -> Result<R, ExternError>
    where
        F: for<'gc> FnOnce(Context<'gc>) -> Result<R, Error<'gc>>,
    {
        self.enter(move |ctx| f(ctx).map_err(Error::into_extern))
    }

    /// Compile a script into a closure that uses the global environment.
    ///
    /// This is equivalent to [`Closure::load`], except that if there is not enough memory to compile the
    /// script then it tries again after collecting all garbage.
    #[cfg(feature = "compiler")]
    pub fn load(
        &mut self,
        name: Option<&str>,
        source: &[u8],
    ) -> Result<StashedClosure, ExternError> {
        self.load_with(|ctx| Ok(Closure::load(ctx, name, source)?))
    }

    /// Load precompiled code into a closure that uses the global environment.
    ///
    /// The bytecode must be aligned to 4 bytes. Normally it is included in the firmware with
    /// [`include_bytecode!`](crate::include_bytecode), but it can also be in any other part of the flash
    /// memory that is mapped into the address space. Opcodes, line numbers, and strings are used in place,
    /// so it must not be changed for as long as the program runs.
    ///
    /// All of it is [verified](crate::bytecode::Bytecode::verify) before using it. If there is not enough
    /// memory to load it then this tries again after collecting all garbage.
    pub fn load_bytecode(
        &mut self,
        bytecode: &'static [u8],
    ) -> Result<StashedClosure, ExternError> {
        self.load_bytecode_with(|ctx| Closure::load_bytecode(ctx, bytecode))
    }

    /// Like [`Lua::load_bytecode`], but for bytecode that has already been verified.
    ///
    /// Use this if it is stored where nothing else can change it, after calling
    /// [`Bytecode::verify`](crate::bytecode::Bytecode::verify) once when installing it. It can panic
    /// otherwise, see [`Bytecode::assume_verified`](crate::bytecode::Bytecode::assume_verified).
    pub fn load_verified_bytecode(
        &mut self,
        bytecode: &'static [u8],
    ) -> Result<StashedClosure, ExternError> {
        self.load_bytecode_with(|ctx| Closure::load_verified_bytecode(ctx, bytecode))
    }

    fn load_bytecode_with(
        &mut self,
        load: impl for<'gc> Fn(Context<'gc>) -> Result<Closure<'gc>, BytecodeError>,
    ) -> Result<StashedClosure, ExternError> {
        self.load_with(|ctx| {
            load(ctx).map_err(|err| match err {
                BytecodeError::OutOfMemory(err) => err.into(),
                err => err.into(),
            })
        })
    }

    fn load_with(
        &mut self,
        load: impl for<'gc> Fn(Context<'gc>) -> Result<Closure<'gc>, Error<'gc>>,
    ) -> Result<StashedClosure, ExternError> {
        let mut load = || self.try_enter(|ctx| load(ctx).map(|closure| ctx.stash(closure)));
        match load() {
            // `Lua::enter` has already collected garbage because of this error.
            Err(ExternError::Runtime(err)) if err.is_out_of_memory() => load(),
            result => result,
        }
    }

    /// Run the given executor to completion.
    ///
    /// This will periodically exit the arena in order to collect garbage concurrently with running
    /// Lua code.
    pub fn finish(&mut self, executor: &StashedExecutor) -> Result<(), BadThreadMode> {
        loop {
            let mut fuel = Fuel::with(FUEL_PER_GC);

            if self.enter(|ctx| ctx.fetch(executor).step(ctx, &mut fuel))? {
                break;
            }
        }

        Ok(())
    }

    /// Run the given executor to completion and then take return values from the returning thread.
    ///
    /// This is equivalent to calling `Lua::finish` on an executor and then calling
    /// `Executor::take_result` yourself.
    pub fn execute<R: for<'gc> FromMultiValue<'gc>>(
        &mut self,
        executor: &StashedExecutor,
    ) -> Result<R, ExternError> {
        self.finish(executor).map_err(RuntimeError::new)?;
        self.try_enter(|ctx| ctx.fetch(executor).take_result::<R>(ctx)?)
    }

    /// Like [`Lua::execute`], but shares the CPU with other tasks and can be paused.
    ///
    /// Other tasks of the same async executor can run after every 1024 units of fuel. While `interrupt`
    /// is paused this does not use any CPU time at all. This works with any async executor.
    ///
    /// Dropping the returned future is another way to pause: the Lua code does not lose its state, and
    /// continues when this is called again with the same `executor`. In the meantime, `Lua` can be used
    /// for something else.
    ///
    /// ```
    /// use issimo::{Executor, ExternError, Interrupt, Lua};
    ///
    /// // Call `LUA_INTERRUPT.pause()` and `LUA_INTERRUPT.resume()` from any task or interrupt handler.
    /// static LUA_INTERRUPT: Interrupt = Interrupt::new();
    ///
    /// async fn run_script(lua: &mut Lua, source: &[u8]) -> Result<(), ExternError> {
    ///     let closure = lua.load(None, source)?;
    ///     let executor =
    ///         lua.enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(&closure).into(), ())));
    ///     lua.execute_async(&executor, &LUA_INTERRUPT).await
    /// }
    /// ```
    pub async fn execute_async<R: for<'gc> FromMultiValue<'gc>>(
        &mut self,
        executor: &StashedExecutor,
        interrupt: &'static Interrupt,
    ) -> Result<R, ExternError> {
        loop {
            interrupt.resumed().await;
            let mut fuel = Fuel::with(FUEL_PER_GC).with_interrupt(interrupt);
            if self
                .enter(|ctx| ctx.fetch(executor).step(ctx, &mut fuel))
                .map_err(RuntimeError::new)?
            {
                return self.try_enter(|ctx| ctx.fetch(executor).take_result::<R>(ctx)?);
            }
            yield_now().await;
        }
    }
}

// Garbage can't be collected while running, so on systems with little memory we should not do this for
// too long.
const FUEL_PER_GC: i32 = 1024;

/// Let the async executor run other tasks.
async fn yield_now() {
    let mut yielded = false;
    future::poll_fn(|cx| {
        if yielded {
            Poll::Ready(())
        } else {
            yielded = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    })
    .await
}

#[cfg(feature = "compiler")]
pub(crate) const DEFAULT_MAX_NESTING: usize = 64;

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
enum MemoryState {
    Normal,
    /// An operation is going to be repeated after collecting garbage.
    Retrying,
    /// All garbage has just been collected, and nothing else has been done yet.
    Released,
}

/// The callbacks returned by `pairs` and `ipairs`. The VM does not have to call these to use them in a
/// `for` loop.
#[derive(Copy, Clone, Default, Collect)]
#[collect(no_drop)]
pub(crate) struct Iterators<'gc> {
    pub next: Option<Callback<'gc>>,
    pub ipairs: Option<Callback<'gc>>,
}

#[derive(Copy, Clone, Collect)]
#[collect(no_drop)]
struct State<'gc> {
    globals: Table<'gc>,
    registry: Registry<'gc>,
    strings: InternedStringSet<'gc>,
    finalizers: Finalizers<'gc>,
    memory_state: Gc<'gc, Cell<MemoryState>>,
    memory_error: Gc<'gc, RuntimeError>,
    string_metatable: Gc<'gc, Lock<Option<Table<'gc>>>>,
    iterators: Gc<'gc, Lock<Iterators<'gc>>>,
    index_names: Gc<'gc, [String<'gc>; 2]>,
    #[cfg(feature = "compiler")]
    max_nesting: Gc<'gc, Cell<usize>>,
}

impl<'gc> State<'gc> {
    fn new(mc: &Mutation<'gc>) -> State<'gc> {
        let strings = InternedStringSet::new(mc);
        // This has to be available even if there is no more memory.
        strings.intern_static(mc, Error::OUT_OF_MEMORY.as_bytes());
        Self {
            globals: Table::new(mc),
            registry: Registry::new(mc),
            strings,
            finalizers: Finalizers::new(mc),
            memory_state: Gc::new_static(mc, Cell::new(MemoryState::Normal)),
            memory_error: Gc::new(mc, RuntimeError::new(mc.metrics().out_of_memory())),
            string_metatable: Gc::new(mc, Lock::new(None)),
            iterators: Gc::new(mc, Lock::new(Iterators::default())),
            index_names: Gc::new(
                mc,
                [MetaMethod::Index, MetaMethod::NewIndex]
                    .map(|m| strings.intern_static(mc, m.name().as_bytes())),
            ),
            #[cfg(feature = "compiler")]
            max_nesting: Gc::new_static(mc, Cell::new(DEFAULT_MAX_NESTING)),
        }
    }

    fn ctx(&'gc self, mutation: &'gc Mutation<'gc>) -> Context<'gc> {
        Context {
            mutation,
            state: self,
        }
    }
}
