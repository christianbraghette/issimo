use alloc::{
    alloc::{alloc, dealloc},
    vec::Vec,
};
use core::{
    alloc::Layout,
    cell::{Cell, RefCell},
    mem,
    ops::Deref,
    ptr,
};

use crate::{
    collect::Collect,
    dyn_sized::DynSized,
    heap::{Heap, Policy, SweepBudget, SweepStep},
    metrics::{Account, MemoryError, Metrics},
    types::{box_size, CollectVtable, GcBox, GcColor, Invariant, WORD},
    Gc,
};

/// Handle value given by arena callbacks during construction and mutation. Allows allocating new
/// `Gc` pointers and internally mutating values held by `Gc` pointers.
#[repr(transparent)]
pub struct Mutation<'gc> {
    context: Context,
    _invariant: Invariant<'gc>,
}

impl<'gc> Mutation<'gc> {
    #[inline]
    pub fn metrics(&self) -> &Metrics {
        self.context.metrics()
    }

    /// Make sure that at least a few dozen small objects can be allocated without failing, and
    /// without exceeding the memory limit.
    ///
    /// Methods like [`Gc::new`] can't return an error. Instead of handling errors for every small
    /// allocation, call this before doing a small (and bounded) number of them.
    #[inline]
    pub fn ensure_headroom(&self) -> Result<(), MemoryError> {
        self.context.heap.borrow_mut().ensure_headroom()
    }

    /// Check if the given amount of memory is currently available, in blocks of a few hundred bytes,
    /// by actually allocating (and immediately freeing) it.
    pub fn probe_memory(&self, bytes: usize) -> Result<(), MemoryError> {
        const LAYOUT: Layout = Layout::new::<[usize; 128]>();

        self.metrics().check_memory_limit(bytes)?;
        let mut blocks: *mut u8 = ptr::null_mut();
        let mut available = 0;
        // SAFETY: every block is used to store a pointer to the previous one.
        unsafe {
            while available < bytes {
                let block = alloc(LAYOUT);
                if block.is_null() {
                    break;
                }
                (block as *mut *mut u8).write(blocks);
                blocks = block;
                available += LAYOUT.size();
            }
            while !blocks.is_null() {
                let next = (blocks as *mut *mut u8).read();
                dealloc(blocks, LAYOUT);
                blocks = next;
            }
        }
        if available < bytes {
            Err(self.metrics().out_of_memory())
        } else {
            Ok(())
        }
    }

    /// IF we are in the marking phase AND the `parent` pointer is colored black AND the `child` (if
    /// given) is colored white, then change the `parent` color to gray and enqueue it for tracing.
    ///
    /// This operation is known as a "backwards write barrier". Calling this method is one of the
    /// safe ways for the value in the `parent` pointer to use internal mutability to adopt the
    /// `child` pointer without invalidating the color invariant.
    ///
    /// If the `child` parameter is given, then calling this method ensures that the `parent`
    /// pointer may safely adopt the `child` pointer. If no `child` is given, then calling this
    /// method is more general, and it ensures that the `parent` pointer may adopt *any* child
    /// pointer(s) before collection is next triggered.
    #[inline]
    pub fn backward_barrier(&self, parent: Gc<'gc, ()>, child: Option<Gc<'gc, ()>>) {
        self.context
            .backward_barrier(parent.as_box(), child.map(|p| p.as_box()))
    }

    /// IF we are in the marking phase AND the `parent` pointer (if given) is colored black, AND
    /// the `child` is colored white, then immediately change the `child` to gray and enqueue it
    /// for tracing.
    ///
    /// This operation is known as a "forwards write barrier". Calling this method is one of the
    /// safe ways for the value in the `parent` pointer to use internal mutability to adopt the
    /// `child` pointer without invalidating the color invariant.
    ///
    /// If the `parent` parameter is given, then calling this method ensures that the `parent`
    /// pointer may safely adopt the `child` pointer. If no `parent` is given, then calling this
    /// method is more general, and it ensures that the `child` pointer may be adopted by *any*
    /// parent pointer(s) before collection is next triggered.
    #[inline]
    pub fn forward_barrier(&self, parent: Option<Gc<'gc, ()>>, child: Gc<'gc, ()>) {
        self.context
            .forward_barrier(parent.map(|p| p.as_box()), child.as_box())
    }

    #[inline]
    pub(crate) fn allocate<T: Collect + 'gc>(&self, t: T) -> GcBox {
        self.context.allocate(t)
    }

    #[inline]
    pub(crate) unsafe fn allocate_dyn<T: DynSized + 'gc>(
        &self,
        size: usize,
        policy: Policy,
        init: impl FnOnce(*mut T),
    ) -> Result<GcBox, MemoryError> {
        self.context.allocate_dyn(size, policy, init)
    }

    #[inline]
    pub(crate) fn allocate_buffer(
        &self,
        words: usize,
        policy: Policy,
    ) -> Result<GcBox, MemoryError> {
        self.context.allocate_buffer(words, policy)
    }

    #[inline]
    pub(crate) unsafe fn resize_buffer(
        &self,
        gc_box: GcBox,
        used: usize,
        words: usize,
        policy: Policy,
    ) -> Result<(), MemoryError> {
        self.context.resize_buffer(gc_box, used, words, policy)
    }

    #[inline]
    pub(crate) unsafe fn free_buffer(&self, gc_box: GcBox) {
        self.context.free_buffer(gc_box)
    }

    #[inline]
    pub(crate) fn upgrade(&self, gc_box: GcBox) -> bool {
        self.context.upgrade(gc_box)
    }
}

/// Handle value given to finalization callbacks in `MarkedArena`.
///
/// Derefs to `Mutation<'gc>` to allow for arbitrary mutation, but adds additional powers to examine
/// the state of the fully marked arena.
#[repr(transparent)]
pub struct Finalization<'gc> {
    context: Context,
    _invariant: Invariant<'gc>,
}

impl<'gc> Deref for Finalization<'gc> {
    type Target = Mutation<'gc>;

    fn deref(&self) -> &Self::Target {
        // SAFETY: Finalization and Mutation are #[repr(transparent)]
        unsafe { mem::transmute::<&Self, &Mutation>(&self) }
    }
}

impl<'gc> Finalization<'gc> {
    #[inline]
    pub(crate) fn resurrect(&self, gc_box: GcBox) {
        self.context.resurrect(gc_box)
    }

    /// Add everything that is resurrected from now on to an [`Account`], including what is only reachable from
    /// there. This ends with the next call, or when the arena starts sweeping.
    pub fn count_memory(&self, account: Option<&Account>) {
        self.context.count_memory(account, false);
    }
}

/// Handle value given by arena callbacks during garbage collection, which must be passed through
/// `Collect::trace` implementations.
#[repr(transparent)]
pub struct Collection {
    context: Context,
}

impl Collection {
    #[inline]
    pub fn metrics(&self) -> &Metrics {
        self.context.metrics()
    }

    /// Set the [`Account`] for the current part of the arena, replacing the result of the previous cycle.
    ///
    /// This must only be called by [`Collect::trace_part`], otherwise the result is not useful.
    pub fn count_memory(&self, account: &Account) {
        self.context.count_memory(Some(account), true);
    }

    /// Called while tracing an object to count memory that it owns outside of the arena. This has no other
    /// effect, see also [`Metrics::mark_external_allocation`].
    #[inline]
    pub fn count_external(&self, bytes: usize) {
        let counted = &self.context.counted_external;
        counted.set(counted.get().saturating_add(bytes));
    }

    #[inline]
    pub(crate) fn trace(&self, gc_box: GcBox) {
        self.context.trace(gc_box)
    }

    #[inline]
    pub(crate) fn trace_weak(&self, gc_box: GcBox) {
        self.context.trace_weak(gc_box)
    }

    #[inline]
    pub(crate) fn trace_buffer(&self, gc_box: GcBox) {
        self.context.trace_buffer(gc_box)
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub(crate) enum Phase {
    Mark,
    Sweep,
    Sleep,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub(crate) enum EarlyStop {
    BeforeSweep,
    AfterSweep,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub(crate) enum Until {
    /// Collect until there is no allocation debt.
    NoDebt,
    /// Collect until the end of the cycle (or until the point given by `EarlyStop`).
    Finished,
}

/// The maximum size of the queues, or half of the number of handles if that is larger.
///
/// The number of gray objects can be as large as the number of objects, and allocating a queue for all of
/// them exactly when the system is low on memory is a bad idea. If there are more gray objects than this, or
/// not enough memory for a larger queue, then we find them by scanning all of the handles. That is slow,
/// especially for a large heap in external memory. The queues only exist while marking.
const MIN_GRAY_QUEUE_LIMIT: usize = 256;

pub(crate) struct Context {
    metrics: Metrics,
    phase: Cell<Phase>,

    root_needs_trace: Cell<bool>,
    /// The next part of the root object to trace, or `None` if all of them have been traced.
    next_part: Cell<Option<usize>>,
    /// What is being traced belongs to this account.
    count: RefCell<Option<Count>>,
    /// All external memory of traced objects, only differences of this are used.
    counted_external: Cell<usize>,

    heap: RefCell<Heap>,

    /// A queue of gray objects, used during `Phase::Mark`.
    /// This holds traceable objects that have yet to be traced.
    gray: RefCell<Vec<GcBox>>,

    // A queue of gray objects that became gray as a result
    // of a write barrier.
    gray_again: RefCell<Vec<GcBox>>,

    /// If not zero, there may be gray objects that are not in any of the queues. This is the number
    /// of handles that we still have to look at to be sure that there are none.
    gray_scan_remaining: Cell<usize>,
    gray_scan_index: Cell<usize>,
    /// The number of handles when `gray_scan_remaining` has been set. If it has changed since then, the
    /// remaining handles are not the next ones anymore.
    gray_scan_capacity: Cell<usize>,
}

struct Count {
    account: Account,
    /// The total when this was started.
    start: usize,
    /// Whether this is everything that belongs to the account.
    is_complete: bool,
}

impl Drop for Context {
    fn drop(&mut self) {
        let heap = mem::replace(self.heap.get_mut(), Heap::new(self.metrics.clone()));
        // SAFETY: the context owns its GC'd objects
        unsafe { heap.drop_all(|size| self.metrics.mark_gc_deallocated(size)) }
    }
}

impl Context {
    pub(crate) unsafe fn new() -> Context {
        let metrics = Metrics::new();
        Context {
            phase: Cell::new(Phase::Sleep),
            root_needs_trace: Cell::new(true),
            next_part: Cell::new(None),
            count: RefCell::new(None),
            counted_external: Cell::new(0),
            heap: RefCell::new(Heap::new(metrics.clone())),
            metrics,
            gray: RefCell::new(Vec::new()),
            gray_again: RefCell::new(Vec::new()),
            gray_scan_remaining: Cell::new(0),
            gray_scan_index: Cell::new(0),
            gray_scan_capacity: Cell::new(0),
        }
    }

    #[inline]
    pub(crate) unsafe fn mutation_context<'gc>(&self) -> &Mutation<'gc> {
        mem::transmute::<&Self, &Mutation>(&self)
    }

    #[inline]
    fn collection_context(&self) -> &Collection {
        // SAFETY: `Collection` is `repr(transparent)`
        unsafe { mem::transmute::<&Self, &Collection>(self) }
    }

    #[inline]
    pub(crate) unsafe fn finalization_context<'gc>(&self) -> &Finalization<'gc> {
        mem::transmute::<&Self, &Finalization>(&self)
    }

    #[inline]
    pub(crate) fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    pub(crate) fn reserved_memory(&self) -> usize {
        self.heap.borrow().reserved()
    }

    #[inline]
    pub(crate) fn root_barrier(&self) {
        if self.phase.get() == Phase::Mark {
            self.root_needs_trace.set(true);
        }
    }

    #[inline]
    pub(crate) fn phase(&self) -> Phase {
        self.phase.get()
    }

    #[inline]
    pub(crate) fn gray_remaining(&self) -> bool {
        !self.gray.borrow().is_empty()
            || !self.gray_again.borrow().is_empty()
            || self.root_needs_trace.get()
            || self.gray_scan_remaining.get() != 0
    }

    fn count_memory(&self, account: Option<&Account>, is_complete: bool) {
        let total = self
            .metrics
            .traced_gc_bytes()
            .wrapping_add(self.counted_external.get());
        let count = account.map(|account| {
            if is_complete {
                account.start_count();
            }
            Count {
                account: account.clone(),
                start: total,
                is_complete,
            }
        });
        if let Some(previous) = self.count.replace(count) {
            let bytes = total.wrapping_sub(previous.start);
            if previous.is_complete {
                previous.account.finish_count(bytes);
            } else {
                previous.account.add_counted(bytes);
            }
        }
    }

    /// Enqueue an object which has just become gray.
    fn enqueue_gray(&self, queue: &RefCell<Vec<GcBox>>, gc_box: GcBox) {
        let mut queue = queue.borrow_mut();
        if queue.len() < queue.capacity() || self.grow_gray_queue(&mut queue) {
            queue.push(gc_box);
        } else {
            self.start_gray_scan(self.heap.borrow().handle_capacity());
        }
    }

    /// Returns false if the queue can't be larger than it is.
    #[cold]
    fn grow_gray_queue(&self, queue: &mut Vec<GcBox>) -> bool {
        let limit = (self.heap.borrow().handle_capacity() / 2).max(MIN_GRAY_QUEUE_LIMIT);
        let additional = queue
            .len()
            .clamp(32, 1024)
            .min(limit.saturating_sub(queue.len()));
        additional > 0
            && self
                .metrics
                .has_memory_for(additional * mem::size_of::<GcBox>())
            && queue.try_reserve_exact(additional).is_ok()
    }

    fn start_gray_scan(&self, capacity: usize) {
        self.gray_scan_remaining.set(capacity);
        self.gray_scan_capacity.set(capacity);
    }

    /// Find a gray object which may not be in any queue. The normal gray queue must be empty.
    fn scan_gray(&self) -> Option<GcBox> {
        let heap = self.heap.borrow();
        let capacity = heap.handle_capacity();
        if self.gray_scan_remaining.get() != 0 && self.gray_scan_capacity.get() != capacity {
            self.start_gray_scan(capacity);
        }
        while self.gray_scan_remaining.get() != 0 {
            let index = self.gray_scan_index.get() % capacity;
            self.gray_scan_index.set(index + 1);

            let gc_box = heap.handle_at(index);
            if gc_box.color() == GcColor::Gray {
                // Do not count this one, so that we only stop after a complete pass over the
                // handles in which there are no gray objects.
                self.start_gray_scan(capacity);
                return Some(gc_box);
            }
            self.gray_scan_remaining
                .set(self.gray_scan_remaining.get() - 1);
        }
        None
    }

    // Do some collection work until either the debt is payed off or we have finished the gc sweep
    // phase. The unit of "work" here is a byte count of objects either turned black or freed, so to
    // completely collect a heap with 1000 bytes of objects should take 1000 units of work, whatever
    // percentage of them are live or not.
    //
    // In order for this to be safe, at the time of call no `Gc` pointers can be live that are not
    // reachable from the given root object, and there must be no live references to the contents of
    // any `Gc`.
    //
    // If we are currently in `Phase::Sleep`, this will transition the collector to `Phase::Mark`.
    pub(crate) unsafe fn do_collection<R: Collect + ?Sized>(
        &self,
        root: &R,
        until: Until,
        early_stop: Option<EarlyStop>,
    ) {
        loop {
            let budget = match until {
                Until::Finished => usize::MAX,
                // Calculating this takes longer than the work for a single object, so do as much as required
                // before looking at it again.
                Until::NoDebt => self.metrics.allocation_debt(),
            };
            if budget == 0 {
                return;
            }
            match self.phase.get() {
                Phase::Sleep => {
                    // Immediately enter the mark phase; no need to update metrics here.
                    self.phase.set(Phase::Mark);
                    self.next_part.set(Some(0));
                }
                Phase::Mark => {
                    if self.mark(root, budget) {
                        continue;
                    }
                    if early_stop == Some(EarlyStop::BeforeSweep) {
                        return;
                    }
                    self.count_memory(None, false);
                    // If we have no gray objects left, we enter the sweep phase.
                    self.phase.set(Phase::Sweep);
                    self.heap.borrow_mut().start_sweep();
                    // The queues are not needed until the next cycle.
                    self.gray.take();
                    self.gray_again.take();
                }
                Phase::Sweep => {
                    if early_stop == Some(EarlyStop::AfterSweep) {
                        return;
                    }
                    let mut budget = SweepBudget::new(budget);
                    let step = self.heap.borrow_mut().sweep(&mut budget);
                    self.metrics
                        .mark_gcs_remembered(budget.kept_count, budget.kept_bytes);
                    self.metrics
                        .mark_gcs_deallocated(budget.freed_count, budget.freed_bytes);
                    match step {
                        SweepStep::Pending => {}
                        SweepStep::Drop(dead) => {
                            // SAFETY: the object was white after marking, so it can't have any
                            // strong pointers. The heap is not borrowed, so that a panic inside of
                            // `drop` leaves everything in a valid state.
                            dead.drop_value(&self.metrics);
                        }
                        SweepStep::Done => {
                            self.root_needs_trace.set(true);
                            self.phase.set(Phase::Sleep);
                            self.metrics.start_cycle();
                            // Collection is done, forcibly exit the loop.
                            return;
                        }
                    }
                }
            }
        }
    }

    /// Trace objects until the budget is used up. Returns false if there is nothing left to trace.
    fn mark<R: Collect + ?Sized>(&self, root: &R, budget: usize) -> bool {
        let external_share = self.metrics.external_share();
        let end = self
            .metrics
            .trace_credits(external_share)
            .saturating_add(budget);
        loop {
            if !self.mark_step(root) {
                return false;
            }
            if self.metrics.trace_credits(external_share) >= end {
                return true;
            }
        }
    }

    /// Trace one object. Returns false if there is nothing left to trace.
    fn mark_step<R: Collect + ?Sized>(&self, root: &R) -> bool {
        // We look for an object first in the normal gray queue, then for all objects which did not fit in
        // there, and then (after all parts of the root object) in the "gray again" queue. Objects from the normal gray queue count as regular
        // work, but objects which are gray a second time have already been counted as work, so we don't
        // double count them. Processing "gray again" objects last also gives them more time to be mutated
        // again without triggering another write barrier.
        let gray = self.gray.borrow_mut().pop().or_else(|| self.scan_gray());
        let next_gray = if let Some(gc_box) = gray {
            self.metrics.mark_gc_traced(gc_box.size_of_box());
            Some(gc_box)
        } else if let Some(part) = self.next_part.get() {
            // Everything that belongs to the previous part has been traced.
            self.count_memory(None, false);
            let has_part = root.trace_part(part, self.collection_context());
            self.next_part.set(has_part.then_some(part + 1));
            return true;
        } else {
            let mut gray_again = self.gray_again.borrow_mut();
            loop {
                match gray_again.pop() {
                    // This has already been found by `scan_gray`, and has not been changed since then.
                    Some(gc_box) if gc_box.color() != GcColor::Gray => {}
                    next => break next,
                }
            }
        };

        if let Some(gc_box) = next_gray {
            // If we have an object in the gray queue, take one, trace it, and turn it black.

            // Our `Collect::trace` call may panic, and if it does the object will be lost from the
            // gray queue but potentially incompletely traced. By catching a panic during
            // `Arena::collect()`, this could lead to memory unsafety.
            //
            // So, if the `Collect::trace` call panics, we need to add the popped object back to the
            // `gray_again` queue. If the panic is caught, this will maybe give it some time to not
            // panic before attempting to collect it again, and also this doesn't invalidate the
            // collection debt math.
            struct DropGuard<'a> {
                cx: &'a Context,
                gc_box: GcBox,
            }

            impl<'a> Drop for DropGuard<'a> {
                fn drop(&mut self) {
                    self.cx.enqueue_gray(&self.cx.gray_again, self.gc_box);
                }
            }

            let guard = DropGuard { cx: self, gc_box };
            debug_assert!(gc_box.is_live());
            unsafe { gc_box.trace_value(self.collection_context()) }
            gc_box.set_color(GcColor::Black);
            mem::forget(guard);
            true
        } else if self.root_needs_trace.get() {
            // We treat the root object as gray if `root_needs_trace` is set, and we process it at
            // the end of the gray queue for the same reason as the "gray again" objects.
            root.trace(self.collection_context());
            self.root_needs_trace.set(false);
            true
        } else {
            false
        }
    }

    fn allocate<T: Collect>(&self, t: T) -> GcBox {
        let (size, align) = (mem::size_of::<T>(), mem::align_of::<T>());
        self.metrics.mark_gc_allocated(box_size(size));
        let mut heap = self.heap.borrow_mut();
        let Ok(gc_box) = heap.allocate(size, align, Policy::Must) else {
            unreachable!()
        };
        // SAFETY: the body has the correct layout for a `T`.
        unsafe { (gc_box.body() as *mut T).write(t) };
        gc_box.init_object(CollectVtable::of::<T>(), T::needs_trace());
        gc_box
    }

    unsafe fn allocate_dyn<T: DynSized>(
        &self,
        size: usize,
        policy: Policy,
        init: impl FnOnce(*mut T),
    ) -> Result<GcBox, MemoryError> {
        let align = mem::align_of::<T>();
        let gc_box = {
            let mut heap = self.heap.borrow_mut();
            let gc_box = heap.allocate(size, align.max(WORD), policy)?;
            // `init` can do anything, including allocating other objects or panicking. Until it's
            // done, this has to look like an untyped buffer.
            gc_box.init_buffer(size.div_ceil(WORD));
            gc_box
        };
        self.metrics.mark_gc_allocated(box_size(size));
        init(gc_box.body() as *mut T);
        gc_box.init_object(CollectVtable::of_dyn::<T>(), T::needs_trace());
        debug_assert_eq!(gc_box.body_layout().0, size);
        Ok(gc_box)
    }

    fn allocate_buffer(&self, words: usize, policy: Policy) -> Result<GcBox, MemoryError> {
        let gc_box = self
            .heap
            .borrow_mut()
            .allocate(words * WORD, WORD, policy)?;
        gc_box.init_buffer(words);
        self.metrics.mark_gc_allocated(box_size(words * WORD));
        Ok(gc_box)
    }

    unsafe fn resize_buffer(
        &self,
        gc_box: GcBox,
        used: usize,
        words: usize,
        policy: Policy,
    ) -> Result<(), MemoryError> {
        let old_words = gc_box.body_layout().0 / WORD;
        if words != old_words {
            self.heap
                .borrow_mut()
                .resize_buffer(gc_box, used, words, policy)?;
            self.metrics.mark_gc_resized(old_words * WORD, words * WORD);
        }
        Ok(())
    }

    unsafe fn free_buffer(&self, gc_box: GcBox) {
        self.metrics.mark_gc_deallocated(gc_box.size_of_box());
        self.heap.borrow_mut().free_buffer(gc_box);
    }

    #[inline]
    fn backward_barrier(&self, parent: GcBox, child: Option<GcBox>) {
        // During the marking phase, if we are mutating a black object, we may add a white object to
        // it and invalidate the invariant that black objects may not point to white objects. Turn
        // the black parent object gray to prevent this.
        if self.phase.get() == Phase::Mark
            && parent.color() == GcColor::Black
            && child
                .map(|c| matches!(c.color(), GcColor::White | GcColor::WhiteWeak))
                .unwrap_or(true)
        {
            // Outline the actual barrier code (which is somewhat expensive and won't be executed
            // often) to promote the inlining of the write barrier.
            #[cold]
            fn barrier(this: &Context, parent: GcBox) {
                // There's no reason to call a barrier on a pointer that can't adopt other pointers,
                // but it is allowed.
                if parent.needs_trace() {
                    parent.set_color(GcColor::Gray);
                    this.enqueue_gray(&this.gray_again, parent);
                }
            }
            barrier(&self, parent);
        }
    }

    #[inline]
    fn forward_barrier(&self, parent: Option<GcBox>, child: GcBox) {
        // During the marking phase, if we are mutating a black object, we may add a white object
        // to it and invalidate the invariant that black objects may not point to white objects.
        // Immediately trace the child white object to turn it gray (or black) to prevent this.
        if self.phase.get() == Phase::Mark
            && parent.map(|p| p.color() == GcColor::Black).unwrap_or(true)
        {
            self.trace(child);
        }
    }

    #[inline]
    fn trace(&self, gc_box: GcBox) {
        match gc_box.color() {
            GcColor::Black | GcColor::Gray => {}
            GcColor::White | GcColor::WhiteWeak => {
                if gc_box.needs_trace() {
                    // A white traceable object is not in the gray queue, becomes gray and enters
                    // the normal gray queue.
                    gc_box.set_color(GcColor::Gray);
                    debug_assert!(gc_box.is_live());
                    self.enqueue_gray(&self.gray, gc_box);
                } else {
                    // A white object that doesn't need tracing simply becomes black.
                    gc_box.set_color(GcColor::Black);
                    self.metrics.mark_gc_traced(gc_box.size_of_box());
                }
            }
        }
    }

    #[inline]
    fn trace_weak(&self, gc_box: GcBox) {
        if gc_box.color() == GcColor::White {
            gc_box.set_color(GcColor::WhiteWeak);
        }
    }

    /// Mark a buffer as reachable. The contents must be traced by its owner.
    #[inline]
    fn trace_buffer(&self, gc_box: GcBox) {
        if gc_box.color() == GcColor::White {
            gc_box.set_color(GcColor::Black);
            self.metrics.mark_gc_traced(gc_box.size_of_box());
        }
    }

    /// Determines whether or not a Gc pointer is safe to be upgraded.
    /// This is used by weak pointers to determine if it can safely upgrade to a strong pointer.
    #[inline]
    fn upgrade(&self, gc_box: GcBox) -> bool {
        // This object has already been freed, definitely not safe to upgrade.
        if !gc_box.is_live() {
            return false;
        }

        // Consider the different possible phases of the GC:
        // * In `Phase::Sleep`, the GC is not running, so we can upgrade.
        //   If the newly-created `Gc` or `GcCell` survives the current `arena.mutate`
        //   call, then the situtation is equivalent to having copied an existing `Gc`/`GcCell`,
        //   or having created a new allocation.
        //
        // * In `Phase::Mark`:
        //   If the newly-created `Gc` or `GcCell` survives the current `arena.mutate`
        //   call, then it must have been stored somewhere, triggering a write barrier.
        //   This will ensure that the new `Gc`/`GcCell` gets traced (if it's now reachable)
        //   before we transition to `Phase::Sweep`.
        //
        // * In `Phase::Sweep`:
        //   If the allocation is `WhiteWeak`, then it's impossible for it to have been freshly-
        //   created during this `Phase::Sweep`. `WhiteWeak` is only  set when a white `GcWeak/
        //   GcWeakCell` is traced. A `GcWeak/GcWeakCell` must be created from an existing `Gc/
        //   GcCell` via `downgrade()`, so `WhiteWeak` means that a `GcWeak` / `GcWeakCell` existed
        //   during the last `Phase::Mark.`
        //
        //   Therefore, a `WhiteWeak` object is guaranteed to be deallocated during this
        //   `Phase::Sweep`, and we must not upgrade it.
        //
        //   Conversely, it's always safe to upgrade a white object that is not `WhiteWeak`.
        //   In order to call `upgrade`, you must have a `GcWeak/GcWeakCell`. Since it is
        //   not `WhiteWeak` there cannot have been any `GcWeak/GcWeakCell`s during the
        //   last `Phase::Mark`, so the weak pointer must have been created during this
        //   `Phase::Sweep`. This is only possible if the underlying allocation was freshly-created
        //   - if the allocation existed during `Phase::Mark` but was not traced, then it
        //   must have been unreachable, which means that the user wouldn't have been able to call
        //   `downgrade`. Therefore, we can safely upgrade, knowing that the object will not be
        //   freed during this phase, despite being white.
        if self.phase.get() == Phase::Sweep && gc_box.color() == GcColor::WhiteWeak {
            return false;
        }
        true
    }

    #[inline]
    fn resurrect(&self, gc_box: GcBox) {
        debug_assert_eq!(self.phase.get(), Phase::Mark);
        debug_assert!(gc_box.is_live());
        self.trace(gc_box);
    }
}
