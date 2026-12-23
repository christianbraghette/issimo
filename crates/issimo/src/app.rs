use alloc::rc::Rc;
use core::{
    cell::Cell,
    ops::{Deref, DerefMut},
};

use issimo_gc::metrics::{Account, Metrics};

use crate::{
    lua::{yield_now, FUEL_PER_GC},
    Executor, ExecutorMode, ExternError, Fuel, Interrupt, Lua, RuntimeError, StashedClosure,
    StashedExecutor,
};

/// An isolated program inside of a [`Lua`] instance, created by [`Lua::create_app`].
///
/// Every app has its own global variables, standard library, modules, registry, and metatables, and it can only
/// use what has been added to it. It can't access anything that belongs to other apps or to the `Lua` instance
/// itself. All of them share the same heap and garbage collector, so an app needs a lot less memory than another
/// `Lua` instance.
///
/// Use [`Lua::app`] to load libraries and scripts into an app, and [`App::start`] and [`Lua::run_apps`] to run
/// them.
///
/// ```
/// use issimo::{ExternError, Lua};
///
/// # fn main() -> Result<(), ExternError> {
/// let mut lua = Lua::empty();
/// let mut apps = Vec::new();
/// for name in ["clock", "weather"] {
///     let mut app = lua.create_app();
///     app.set_memory_limit(Some(64 * 1024));
///
///     let mut scope = lua.app(&app);
///     scope.load_core();
///     scope.enter(|ctx| {
///         ctx.set_global("name", name);
///     });
///     # #[cfg(feature = "compiler")] {
///     let main = scope.load(None, b"counter = (counter or 0) + 1 assert(counter == 1)")?;
///     drop(scope);
///     app.start(&mut lua, &main);
///     # }
///     apps.push(app);
/// }
///
/// // An error in one of them does not affect the others.
/// lua.run_apps(&mut apps, |_, index, _, result| {
///     if let Err(err) = result {
///         println!("app {index} failed: {err}");
///     }
/// });
/// # Ok(())
/// # }
/// ```
///
/// Dropping this removes the app, and its memory is released by the next garbage collection. Its finalizers and
/// variables with the attribute `<close>` are not called anymore.
///
/// # Isolation
///
/// Values must not be moved from one app to another by Rust code, since a table or function also gives access to
/// everything that can be reached from there. Stashed values can only be fetched in the app in which they were
/// stashed, anything else panics. A [`Singleton`](crate::Singleton) also exists once for every app.
pub struct App {
    shared: Rc<AppShared>,
    executor: Option<StashedExecutor>,
    /// Less than zero if it has used more than its share.
    fuel: i32,
}

impl App {
    pub(crate) fn new(shared: Rc<AppShared>) -> Self {
        Self {
            shared,
            executor: None,
            fuel: 0,
        }
    }

    /// Set the maximum value of [`App::memory_usage`].
    ///
    /// This works in the same way as [`Lua::set_memory_limit`], which still applies to all apps together. An app
    /// that needs more than this gets the error `"not enough memory"`, and others are not affected. It can use a
    /// few KB more than the limit, as small objects are allocated in chunks.
    ///
    /// When an app gets close to its limit there has to be a full garbage collection. To not do this too often,
    /// the limit should be at least twice as large as the data in use.
    pub fn set_memory_limit(&self, limit: Option<usize>) {
        self.shared.memory_limit.set(limit);
    }

    pub fn memory_limit(&self) -> Option<usize> {
        self.shared.memory_limit.get()
    }

    /// The memory used by this app, including garbage.
    ///
    /// The garbage collector counts all objects that the app can reach, and everything that it allocates is
    /// added until the next collection. Call [`Lua::gc_collect`] before this to get the exact value.
    pub fn memory_usage(&self) -> usize {
        self.shared.account.memory_usage()
    }

    /// Run a function the next time that [`App::step`] or [`Lua::run_apps`] is called. If something else is
    /// already running it is stopped. Global variables are not changed.
    ///
    /// # Panics
    ///
    /// If the function has not been loaded in this app.
    pub fn start(&mut self, lua: &mut Lua, function: &StashedClosure) {
        // Release the old thread first.
        self.executor = None;
        self.fuel = 0;
        let executor = lua
            .app(self)
            .enter(|ctx| ctx.stash(Executor::start(ctx, ctx.fetch(function).into(), ())));
        self.executor = Some(executor);
    }

    /// Stop running, without calling anything in the app. Its global variables still exist, and it can be started
    /// again.
    pub fn stop(&mut self) {
        self.executor = None;
    }

    /// Returns false if the app has finished or failed, or if it has not been started.
    pub fn is_running(&self) -> bool {
        self.executor.is_some()
    }

    /// Continue running until the fuel is used up, or until the script calls `coroutine.yield` outside of any
    /// coroutine.
    ///
    /// Returns the result if the app has finished or failed, and otherwise `None`.
    pub fn step(&mut self, lua: &mut Lua, fuel: &mut Fuel) -> Option<Result<(), ExternError>> {
        let executor = self.executor.as_ref()?;
        let mut scope = lua.app(self);
        let mut has_retried = false;
        let is_done = loop {
            let (result, is_retrying) = scope.enter(|ctx| {
                let result = ctx.fetch(executor).step(ctx, fuel);
                (result, ctx.is_retrying_allocation())
            });
            // Garbage has just been collected. Other apps must not run before trying again, as they could use
            // that memory every time, and then this one would never continue or fail.
            if is_retrying && !has_retried && result.is_ok() {
                has_retried = true;
                fuel.clear_interrupt();
                continue;
            }
            break result;
        };
        let result = match is_done {
            Ok(false) => return None,
            Ok(true) => scope.try_enter(|ctx| {
                let executor = ctx.fetch(executor);
                executor.take_result::<()>(ctx)??;
                let has_yielded = executor.mode() == ExecutorMode::Suspended;
                if has_yielded {
                    executor.resume(ctx, ())?;
                }
                Ok(has_yielded)
            }),
            Err(err) => Err(RuntimeError::new(err).into()),
        };
        drop(scope);
        match result {
            Ok(true) => None,
            result => {
                self.executor = None;
                Some(result.map(|_| ()))
            }
        }
    }

    /// Run for a single turn. Apps that have used too much fuel in the previous ones have to wait.
    fn run_turn(
        &mut self,
        lua: &mut Lua,
        interrupt: Option<&'static Interrupt>,
    ) -> Option<Result<(), ExternError>> {
        self.fuel = self.fuel.saturating_add(FUEL_PER_GC).min(FUEL_PER_GC);
        if self.fuel <= 0 {
            return None;
        }
        let mut fuel = Fuel::with(self.fuel);
        if let Some(interrupt) = interrupt {
            fuel = fuel.with_interrupt(interrupt);
        }
        let result = self.step(lua, &mut fuel);
        self.fuel = fuel.remaining();
        result
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.shared.is_closed.set(true);
        self.shared.has_closed_apps.set(true);
    }
}

/// Gives access to an [`App`], returned by [`Lua::app`].
///
/// This is the same `Lua` instance, but all of its methods use the app instead: its global variables, registry,
/// and memory limit. Anything that affects the whole instance, like [`Lua::gc_collect`], still does.
pub struct AppScope<'a> {
    lua: &'a mut Lua,
    previous: Option<Rc<AppShared>>,
}

impl<'a> AppScope<'a> {
    pub(crate) fn new(lua: &'a mut Lua, app: &App) -> Self {
        let previous = lua.replace_app(Some(app.shared.clone()));
        Self { lua, previous }
    }
}

impl Deref for AppScope<'_> {
    type Target = Lua;

    fn deref(&self) -> &Lua {
        self.lua
    }
}

impl DerefMut for AppScope<'_> {
    fn deref_mut(&mut self) -> &mut Lua {
        self.lua
    }
}

impl Drop for AppScope<'_> {
    fn drop(&mut self) {
        self.lua.replace_app(self.previous.take());
    }
}

/// The part of an app that can be used without entering the arena.
pub(crate) struct AppShared {
    pub(crate) account: Account,
    pub(crate) memory_limit: Cell<Option<usize>>,
    /// The value of `Metrics::allocated_since_collection` when the app has been entered.
    entered: Cell<Option<usize>>,
    pub(crate) is_closed: Cell<bool>,
    /// The same one for all apps.
    has_closed_apps: Rc<Cell<bool>>,
}

impl AppShared {
    pub(crate) fn new(has_closed_apps: Rc<Cell<bool>>) -> Self {
        Self {
            account: Account::new(),
            memory_limit: Cell::new(None),
            entered: Cell::new(None),
            is_closed: Cell::new(false),
            has_closed_apps,
        }
    }

    /// What has been allocated since the app has been entered, which is not in the account yet.
    fn allocated_now(&self, metrics: &Metrics) -> usize {
        self.entered.get().map_or(0, |entered| {
            metrics.allocated_since_collection().saturating_sub(entered)
        })
    }

    pub(crate) fn memory_usage(&self, metrics: &Metrics) -> usize {
        self.account
            .memory_usage()
            .saturating_add(self.allocated_now(metrics))
    }

    pub(crate) fn allocated_since_collection(&self, metrics: &Metrics) -> usize {
        self.account
            .allocated_since_collection()
            .saturating_add(self.allocated_now(metrics))
    }
}

/// While this exists, all allocations belong to an app and are limited by what it is allowed to use.
pub(crate) struct Allocating<'a> {
    app: &'a AppShared,
    metrics: &'a Metrics,
    global_limit: Option<usize>,
}

impl<'a> Allocating<'a> {
    pub(crate) fn new(app: &'a AppShared, metrics: &'a Metrics) -> Self {
        let global_limit = metrics.memory_limit();
        if let Some(limit) = app.memory_limit.get() {
            let available = limit.saturating_sub(app.account.memory_usage());
            let limit = metrics.memory_usage().saturating_add(available);
            metrics.set_memory_limit(Some(global_limit.map_or(limit, |global| global.min(limit))));
        }
        app.entered.set(Some(metrics.allocated_since_collection()));
        Self {
            app,
            metrics,
            global_limit,
        }
    }
}

impl Drop for Allocating<'_> {
    fn drop(&mut self) {
        let allocated = self.app.allocated_now(self.metrics);
        self.app.account.add_allocated(allocated);
        self.app.entered.set(None);
        self.metrics.set_memory_limit(self.global_limit);
    }
}

impl Lua {
    /// Run all apps that have been [started](App::start), until every one of them has finished or failed.
    ///
    /// They take turns of up to 1024 units of fuel. A turn also ends when the script calls `coroutine.yield`
    /// outside of any coroutine, which should be done while waiting for something. An app that has used more
    /// than its share, for example in a slow callback, skips some of the next turns.
    ///
    /// `on_exit` is called with the index and the result of each app that does not run anymore, and can start
    /// it again.
    pub fn run_apps(
        &mut self,
        apps: &mut [App],
        mut on_exit: impl FnMut(&mut Lua, usize, &mut App, Result<(), ExternError>),
    ) {
        while apps.iter().any(App::is_running) {
            for (index, app) in apps.iter_mut().enumerate() {
                if let Some(result) = app.run_turn(self, None) {
                    on_exit(self, index, app, result);
                }
            }
        }
    }

    /// Like [`Lua::run_apps`], but shares the CPU with other tasks and can be paused, as described for
    /// [`Lua::execute_async`].
    ///
    /// Other tasks can run after the turn of each app. The returned future can be dropped to pause all apps. To
    /// add or remove some of them, do this and then call this method again.
    pub async fn run_apps_async(
        &mut self,
        apps: &mut [App],
        interrupt: &'static Interrupt,
        mut on_exit: impl FnMut(&mut Lua, usize, &mut App, Result<(), ExternError>),
    ) {
        while apps.iter().any(App::is_running) {
            for (index, app) in apps.iter_mut().enumerate() {
                if !app.is_running() {
                    continue;
                }
                interrupt.resumed().await;
                if let Some(result) = app.run_turn(self, Some(interrupt)) {
                    on_exit(self, index, app, result);
                }
                yield_now().await;
            }
        }
    }
}
