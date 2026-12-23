use alloc::{rc::Rc, vec::Vec};
use core::{cell::Cell, pin::Pin};

use issimo_gc::{lock::RefLock, metrics::MemoryError, Collect, Finalization, Gc, GcWeak, Mutation};

use crate::{
    table::{raw::WeakMode, TableInner},
    thread::ThreadInner,
    BoxSequence, Context, Error, Execution, Function, MetaMethod, Sequence, SequencePoll, Stack,
    Table, Thread, Value,
};

/// Everything that has to be done at the end of the marking phase of the garbage collector: closing the
/// upvalues of dead threads, removing dead entries from weak tables, and keeping objects alive for their
/// `__gc` metamethod.
#[derive(Copy, Clone, Collect)]
#[collect(no_drop)]
pub struct Finalizers<'gc>(Gc<'gc, RefLock<FinalizersState<'gc>>>);

impl<'gc> Finalizers<'gc> {
    const THREAD_ERR: &'static str = "thread finalization was missed";
    const TABLE_ERR: &'static str = "table finalization was missed";

    pub(crate) fn new(mc: &Mutation<'gc>) -> Self {
        Finalizers(Gc::new(mc, RefLock::default()))
    }

    /// Make sure that another thread can be registered without having to allocate memory.
    pub(crate) fn reserve_thread(&self, mc: &Mutation<'gc>) -> Result<(), MemoryError> {
        let threads = &mut self.0.borrow_mut(mc).threads;
        threads
            .try_reserve(1)
            .map_err(|_| mc.metrics().out_of_memory())
    }

    pub(crate) fn register_thread(&self, mc: &Mutation<'gc>, ptr: Gc<'gc, ThreadInner<'gc>>) {
        self.0.borrow_mut(mc).threads.push(Gc::downgrade(ptr));
    }

    /// Apply the fields `__mode` and `__gc` of the metatable of a table. As in PUC-Rio Lua, `__gc` must
    /// already be present at this time. The same applies to `__mode`.
    ///
    /// Nothing is changed if this returns an error.
    pub(crate) fn register_table(
        &self,
        ctx: Context<'gc>,
        table: Table<'gc>,
        metatable: Option<Table<'gc>>,
    ) -> Result<(), MemoryError> {
        let mut weak = WeakMode::default();
        let mut has_finalizer = false;
        if let Some(metatable) = metatable {
            if let Value::String(mode) = metatable.get_value(ctx, "__mode") {
                weak.keys = mode.as_bytes().contains(&b'k');
                weak.values = mode.as_bytes().contains(&b'v');
            }
            has_finalizer = !metatable.get_value(ctx, MetaMethod::Gc).is_nil();
        }

        let inner = table.into_inner();
        let is_weak = weak != WeakMode::default();
        let (is_registered, is_finalized) = {
            let state = inner.borrow();
            (
                state.raw_table.is_weak_registered,
                state.raw_table.is_finalizer_registered,
            )
        };
        let error = |_| ctx.metrics().out_of_memory();

        if has_finalizer && !is_finalized {
            let state = &mut *self.0.borrow_mut(&ctx);
            state.finalized_tables.try_reserve(1).map_err(error)?;
            // Objects are added to this while collecting garbage, where no error is possible.
            let count = state.finalized_tables.len() + 1;
            state.pending.try_reserve(count).map_err(error)?;
        }
        if is_weak && !is_registered {
            let state = &mut *self.0.borrow_mut(&ctx);
            state.weak_tables.try_reserve(1).map_err(error)?;
            state.weak_tables.push(Gc::downgrade(inner));
        }

        let mut table_state = inner.borrow_mut(&ctx);
        table_state.raw_table.is_weak_registered |= is_weak;
        // SAFETY: It has just been registered if it is weak, and this is only undone when it is dead.
        unsafe { table_state.raw_table.set_weak_mode(weak) };
        if has_finalizer && !is_finalized {
            table_state.raw_table.is_finalizer_registered = true;
            let state = &mut *self.0.borrow_mut(&ctx);
            state.finalized_tables.push(Gc::downgrade(inner));
        }
        Ok(())
    }

    /// The next object for which the `__gc` metamethod has to be called.
    ///
    /// Returns `None` while any other one is running, so that finalizers are never nested.
    pub(crate) fn pop_pending(&self, ctx: Context<'gc>) -> Option<(Table<'gc>, Function<'gc>)> {
        {
            let state = self.0.borrow();
            if state.pending.is_empty() || state.is_running.0.get() {
                return None;
            }
        }
        loop {
            let table = self.0.borrow_mut(&ctx).pending.pop()?;
            let metamethod = table
                .metatable()
                .map(|mt| mt.get_value(ctx, MetaMethod::Gc));
            if let Some(Value::Function(function)) = metamethod {
                return Some((table, function));
            }
        }
    }

    /// The frame below a `__gc` metamethod.
    pub(crate) fn run_sequence(&self, mc: &Mutation<'gc>) -> BoxSequence<'gc> {
        BoxSequence::new(mc, RunFinalizer::new(&self.0.borrow().is_running))
    }

    /// Keep everything alive that is only reachable through live upvalues of dead threads, or through live
    /// keys of ephemeron tables.
    ///
    /// Returns true if there was anything. Then the arena must be *fully re-marked*, and this must be
    /// called again.
    pub(crate) fn prepare(&self, fc: &Finalization<'gc>) -> bool {
        let state = self.0.borrow();
        let mut resurrected = false;
        for &ptr in &state.threads {
            let thread = Thread::from_inner(ptr.upgrade(fc).expect(Self::THREAD_ERR));
            resurrected |= thread.resurrect_live_upvalues(fc).unwrap();
        }
        for &ptr in &state.weak_tables {
            let table = ptr.upgrade(fc).expect(Self::TABLE_ERR);
            if !Gc::is_dead(fc, table) {
                resurrected |= table.borrow().raw_table.mark_ephemerons(fc);
            }
        }
        resurrected
    }

    /// Resurrect all dead objects that have a finalizer. This must be called after `Finalizers::prepare` has
    /// returned false.
    ///
    /// Returns true if there was anything, then `Finalizers::prepare` must be called again.
    pub(crate) fn resurrect_finalized(&self, fc: &Finalization<'gc>) -> bool {
        let is_dead = |ptr: &GcWeak<'gc, TableInner<'gc>>| {
            Gc::is_dead(fc, ptr.upgrade(fc).expect(Self::TABLE_ERR))
        };
        if !self.0.borrow().finalized_tables.iter().any(is_dead) {
            return false;
        }

        // Weak values do not refer to these objects anymore, but weak keys still do.
        self.remove_dead_entries(fc, false);

        let state = &mut *self.0.borrow_mut(fc);
        let pending = &mut state.pending;
        let old_len = pending.len();
        state.finalized_tables.retain(|ptr| {
            let dead = is_dead(ptr);
            if dead {
                // There is already enough space for all of them.
                pending.push(Table::from_inner(ptr.upgrade(fc).unwrap()));
            }
            !dead
        });
        for table in &pending[old_len..] {
            let table = table.into_inner();
            Gc::resurrect(fc, table);
            // Setting the metatable again will also register it again.
            table.borrow_mut(fc).raw_table.is_finalizer_registered = false;
        }
        // The last one is called first, and older ones are called before the new ones.
        let new_len = pending.len() - old_len;
        pending.rotate_right(new_len);
        true
    }

    fn remove_dead_entries(&self, fc: &Finalization<'gc>, keys: bool) {
        for &ptr in &self.0.borrow().weak_tables {
            let table = ptr.upgrade(fc).expect(Self::TABLE_ERR);
            // Changing a table means that it has to be traced again.
            if !Gc::is_dead(fc, table) && table.borrow().raw_table.has_dead(fc, keys) {
                table.borrow_mut(fc).raw_table.remove_dead(fc, keys);
            }
        }
    }

    /// Take over everything from an app that has been removed, except for calling its `__gc` metamethods. Some
    /// objects may still be alive, and the upvalues of threads have to be closed.
    pub(crate) fn absorb(&self, mc: &Mutation<'gc>, removed: &Self) {
        let mut removed = removed.0.borrow_mut(mc);
        let state = &mut *self.0.borrow_mut(mc);
        state.threads.append(&mut removed.threads);
        state.weak_tables.append(&mut removed.weak_tables);
        removed.finalized_tables.clear();
        removed.pending.clear();
    }

    /// Release the unused memory in the stacks of all threads.
    pub(crate) fn shrink_threads(&self, fc: &Finalization<'gc>) {
        for &ptr in &self.0.borrow().threads {
            if let Some(mut thread) = ptr
                .upgrade(fc)
                .as_ref()
                .and_then(|t| t.try_borrow_mut(fc).ok())
            {
                thread.shrink();
            }
        }
    }

    /// The last stage of finalization.
    ///
    /// This must be called after `Finalizers::prepare` has returned false, it will *not* cause any
    /// resurrection.
    ///
    /// The arena must *immediately* transition to `CollectionPhase::Collecting` afterwards to not
    /// miss any finalizers.
    pub(crate) fn finalize(&self, fc: &Finalization<'gc>) {
        self.remove_dead_entries(fc, true);

        let mut state = self.0.borrow_mut(fc);
        state.threads.retain(|&ptr| {
            let ptr = ptr.upgrade(fc).expect(Self::THREAD_ERR);
            if Gc::is_dead(fc, ptr) {
                Thread::from_inner(ptr).reset(fc).unwrap();
                false
            } else {
                true
            }
        });
        state
            .weak_tables
            .retain(|&ptr| !Gc::is_dead(fc, ptr.upgrade(fc).expect(Self::TABLE_ERR)));
    }
}

#[derive(Default, Collect)]
#[collect(no_drop)]
struct FinalizersState<'gc> {
    threads: Vec<GcWeak<'gc, ThreadInner<'gc>>>,
    weak_tables: Vec<GcWeak<'gc, TableInner<'gc>>>,
    /// All tables with a `__gc` metamethod that have not been finalized yet.
    finalized_tables: Vec<GcWeak<'gc, TableInner<'gc>>>,
    /// Tables which are only alive because their `__gc` metamethod has not been called yet, the last one is
    /// the next one.
    pending: Vec<Table<'gc>>,
    is_running: Running,
}

/// Whether there is a `RunFinalizer`.
#[derive(Default, Clone, Collect)]
#[collect(require_static)]
struct Running(Rc<Cell<bool>>);

/// Ignores all errors and return values of a finalizer.
#[derive(Collect)]
#[collect(require_static)]
struct RunFinalizer(Running);

impl RunFinalizer {
    fn new(running: &Running) -> Self {
        running.0.set(true);
        Self(running.clone())
    }
}

impl Drop for RunFinalizer {
    fn drop(&mut self) {
        // This also happens if the thread that runs it is stopped.
        self.0 .0.set(false);
    }
}

impl<'gc> Sequence<'gc> for RunFinalizer {
    fn poll(
        self: Pin<&mut Self>,
        _ctx: Context<'gc>,
        _exec: Execution<'gc, '_>,
        mut stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        stack.clear();
        Ok(SequencePoll::Return)
    }

    fn error(
        self: Pin<&mut Self>,
        _ctx: Context<'gc>,
        _exec: Execution<'gc, '_>,
        _error: Error<'gc>,
        mut stack: Stack<'gc, '_>,
    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
        stack.clear();
        Ok(SequencePoll::Return)
    }
}
