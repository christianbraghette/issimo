use alloc::rc::Rc;
use core::{cell::Cell, fmt};

/// Tuning parameters for a given garbage collected [`crate::Arena`].
///
/// Factors are stored as fixed point numbers, as most small microcontrollers don't have an FPU and
/// the collector has to look at these very often.
#[derive(Debug, Copy, Clone)]
pub struct Pacing {
    pub(crate) pause_factor: Factor,
    pub(crate) debit_factor: Factor,
    pub(crate) min_sleep: usize,
}

/// An unsigned fixed point number with 8 fractional bits. The maximum value is infinity.
#[derive(Debug, Copy, Clone)]
pub(crate) struct Factor(u32);

impl Factor {
    const ONE: u32 = 1 << 8;

    fn new(v: f32) -> Self {
        // `as` is saturating
        Self((v * Self::ONE as f32) as u32)
    }

    #[inline]
    fn scale(self, v: usize) -> usize {
        if self.0 == u32::MAX {
            if v == 0 {
                0
            } else {
                usize::MAX
            }
        } else {
            let scaled = (v as u64).saturating_mul(self.0 as u64) >> 8;
            usize::try_from(scaled).unwrap_or(usize::MAX)
        }
    }
}

/// Creates a default `Pacing` with `pause_factor` set to 0.5, `timing_factor` set to 0.5,
/// and `min_sleep` set to 4096 (or 2048 on 32-bit systems).
impl Default for Pacing {
    #[inline]
    fn default() -> Pacing {
        const PAUSE_FACTOR: f32 = 0.5;
        const TIMING_FACTOR: f32 = 0.5;
        const MIN_SLEEP: usize = 512 * core::mem::size_of::<usize>();

        Pacing {
            pause_factor: Factor::new(PAUSE_FACTOR),
            debit_factor: timing_to_debit_factor(TIMING_FACTOR),
            min_sleep: MIN_SLEEP,
        }
    }
}

impl Pacing {
    /// The garbage collector will wait until the live size reaches `<current heap size> + <previous
    /// retained size> * pause_multiplier` before beginning a new collection. Must be >= 0.0,
    /// setting this to 0.0 causes the collector to never sleep longer than `min_sleep` before
    /// beginning a new collection.
    #[inline]
    pub fn with_pause_factor(mut self, pause_factor: f32) -> Pacing {
        assert!(pause_factor >= 0.0);
        self.pause_factor = Factor::new(pause_factor);
        self
    }

    /// The garbage collector will try and finish a collection by the time `<current heap size> *
    /// timing_factor` additional bytes are allocated. For example, if the collection is started
    /// when the arena has 100KB live data, and the timing_multiplier is 1.0, the collector should
    /// finish its final phase of this collection after another 100KB has been allocated. Must be >=
    /// 0.0, setting this to 0.0 causes the collector to behave like a stop-the-world collector.
    #[inline]
    pub fn with_timing_factor(mut self, timing_factor: f32) -> Pacing {
        self.debit_factor = timing_to_debit_factor(timing_factor);
        self
    }

    /// The minimum allocation amount during sleep before the arena starts collecting again. This is
    /// mostly useful when the heap is very small to prevent rapidly restarting collections.
    #[inline]
    pub fn with_min_sleep(mut self, min_sleep: usize) -> Pacing {
        self.min_sleep = min_sleep;
        self
    }
}

/// There is not enough memory for an allocation.
///
/// This is returned by fallible methods when the global allocator fails, or when the allocation
/// would exceed the limit set by [`Metrics::set_memory_limit`].
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[non_exhaustive]
pub struct MemoryError {}

impl From<alloc::collections::TryReserveError> for MemoryError {
    fn from(_: alloc::collections::TryReserveError) -> Self {
        MemoryError {}
    }
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not enough memory")
    }
}

impl core::error::Error for MemoryError {}

/// The memory that belongs to one part of an arena, see [`Collect::trace_part`](crate::Collect::trace_part).
///
/// The collector counts everything that is reachable from this part in every cycle. Objects that are
/// reachable from more than one part are only counted for the first one. What has been allocated since then is
/// not known to the collector, and has to be added with [`Account::add_allocated`]. So this is never less than
/// the memory which is really in use, but can contain garbage.
#[derive(Debug, Clone, Default)]
pub struct Account(Rc<AccountInner>);

#[derive(Debug, Default)]
struct AccountInner {
    live: Cell<usize>,
    allocated: Cell<usize>,
}

impl Account {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn memory_usage(&self) -> usize {
        self.0.live.get().saturating_add(self.0.allocated.get())
    }

    /// The memory that has been allocated since the collector has counted it, which is an upper bound for how
    /// much could be freed by another collection.
    #[inline]
    pub fn allocated_since_collection(&self) -> usize {
        self.0.allocated.get()
    }

    #[inline]
    pub fn add_allocated(&self, bytes: usize) {
        add(&self.0.allocated, bytes);
    }

    /// Everything that exists is now going to be counted, but the result is not known until this is done.
    pub(crate) fn start_count(&self) {
        self.0.live.set(self.memory_usage());
        self.0.allocated.set(0);
    }

    pub(crate) fn finish_count(&self, bytes: usize) {
        self.0.live.set(bytes);
    }

    pub(crate) fn add_counted(&self, bytes: usize) {
        add(&self.0.live, bytes);
    }
}

/// Objects which are kept while sweeping count as this fraction of the same amount of traced memory. Without
/// this, a single step could have to look at all of the objects if most of them are alive.
pub(crate) const KEPT_WORK: usize = 4;

#[derive(Debug, Default)]
struct MetricsInner {
    /// Zero if there is no limit.
    memory_limit: Cell<usize>,
    /// Memory owned by the heap, as requested from the global allocator.
    heap_bytes: Cell<usize>,
    memory_pressure: Cell<bool>,

    pacing: Cell<Pacing>,

    total_gcs: Cell<usize>,
    total_gc_bytes: Cell<usize>,
    total_external_bytes: Cell<usize>,

    wakeup_amount: Cell<usize>,

    allocated_gc_bytes: Cell<usize>,
    traced_gcs: Cell<usize>,
    traced_gc_bytes: Cell<usize>,
    freed_gc_bytes: Cell<usize>,

    remembered_gcs: Cell<usize>,
    remembered_gc_bytes: Cell<usize>,

    allocated_external_bytes: Cell<usize>,
    freed_external_bytes: Cell<usize>,
}

#[derive(Clone)]
pub struct Metrics(Rc<MetricsInner>);

impl Metrics {
    pub(crate) fn new() -> Self {
        let this = Self(Default::default());
        this.start_cycle();
        this
    }

    /// Sets the pacing parameters used by the collection algorithm.
    ///
    /// The factors that affect the gc pause time will not take effect until the start of the next
    /// collection.
    #[inline]
    pub fn set_pacing(&self, pacing: Pacing) {
        self.0.pacing.set(pacing);
    }

    /// Returns the total bytes used inside of the arena by all `Gc` pointers and `GcVec` buffers,
    /// including all of the metadata required by the collector.
    #[inline]
    pub fn total_gc_allocation(&self) -> usize {
        self.0.total_gc_bytes.get()
    }

    /// Returns the total bytes that have been marked as externally allocated.
    ///
    /// A call to `Metrics::mark_external_allocation` will increase this count, and a call to
    /// `Metrics::mark_external_deallocation` will decrease it.
    #[inline]
    pub fn total_external_allocation(&self) -> usize {
        self.0.total_external_bytes.get()
    }

    /// Returns the sum of `Metrics::total_gc_allocation()` and
    /// `Metrics::total_external_allocation()`.
    #[inline]
    pub fn total_allocation(&self) -> usize {
        self.0
            .total_gc_bytes
            .get()
            .saturating_add(self.0.total_external_bytes.get())
    }

    /// Set the maximum amount of memory that can be used by the arena, compared to
    /// [`Metrics::memory_usage`].
    ///
    /// This only affects methods that can return a [`MemoryError`]. Everything else is allowed to
    /// exceed the limit, so there should always be some memory available past it.
    pub fn set_memory_limit(&self, limit: Option<usize>) {
        self.0.memory_limit.set(limit.map_or(0, |l| l.max(1)));
    }

    pub fn memory_limit(&self) -> Option<usize> {
        Some(self.0.memory_limit.get()).filter(|&l| l != 0)
    }

    /// The memory that has been requested from the global allocator by the arena (including free
    /// space inside of it), plus all external allocations.
    #[inline]
    pub fn memory_usage(&self) -> usize {
        self.0
            .heap_bytes
            .get()
            .saturating_add(self.0.total_external_bytes.get())
    }

    /// Check whether an allocation would exceed the memory limit.
    #[inline]
    pub fn check_memory_limit(&self, additional: usize) -> Result<(), MemoryError> {
        if self.has_memory_for(additional) {
            Ok(())
        } else {
            Err(self.out_of_memory())
        }
    }

    /// Like `check_memory_limit`, for something that is not required.
    #[inline]
    pub(crate) fn has_memory_for(&self, additional: usize) -> bool {
        let limit = self.0.memory_limit.get();
        limit == 0 || self.memory_usage().saturating_add(additional) <= limit
    }

    /// Create a [`MemoryError`], and record that collecting garbage is urgent.
    #[cold]
    pub fn out_of_memory(&self) -> MemoryError {
        self.0.memory_pressure.set(true);
        MemoryError {}
    }

    /// Returns whether there has been any [`MemoryError`] since the last time that this was called.
    pub fn take_memory_pressure(&self) -> bool {
        self.0.memory_pressure.take()
    }

    /// The memory that has been allocated since the end of the last collection cycle, which is an
    /// upper bound for how much could be freed by another one.
    pub fn allocated_since_collection(&self) -> usize {
        self.0
            .allocated_gc_bytes
            .get()
            .saturating_add(self.0.allocated_external_bytes.get())
    }

    #[inline]
    pub(crate) fn mark_heap_grown(&self, bytes: usize) {
        add(&self.0.heap_bytes, bytes);
    }

    #[inline]
    pub(crate) fn mark_heap_shrunk(&self, bytes: usize) {
        sub(&self.0.heap_bytes, bytes);
    }

    /// All arena allocation causes the arena to accumulate "allocation debt". This debt is then
    /// used to time incremental garbage collection based on the tuning parameters in the current
    /// `Pacing`. The allocation debt is measured in bytes, but will generally increase at a rate
    /// faster than that of allocation so that collection will always complete.
    ///
    /// This is `usize::MAX` if a "stop-the-world" collection is required.
    #[inline]
    pub fn allocation_debt(&self) -> usize {
        // Every allocation in a cycle is a debit.
        let raw_cycle_debits = self
            .0
            .allocated_gc_bytes
            .get()
            .saturating_add(self.0.allocated_external_bytes.get());

        // We do not begin collection at all until the allocations in a cycle reach the wakeup
        // amount.
        let wakeup_amount = self.0.wakeup_amount.get();
        if raw_cycle_debits <= wakeup_amount {
            return 0;
        }

        let total_gcs = self.0.total_gcs.get();
        if total_gcs == 0 {
            // If we have no live `Gc`s, then there is no possible collection to do so always
            // return zero debt.
            return 0;
        }

        let debits = self
            .0
            .pacing
            .get()
            .debit_factor
            .scale(raw_cycle_debits - wakeup_amount);
        if debits == usize::MAX {
            return debits;
        }

        // Tracing or freeing memory counts as a credit, and also looking at memory that is kept.
        let cycle_credits = self
            .0
            .traced_gc_bytes
            .get()
            .saturating_add(self.0.freed_gc_bytes.get())
            .saturating_add(self.estimate_external(self.0.traced_gcs.get(), total_gcs))
            .saturating_add(self.0.freed_external_bytes.get())
            .saturating_add(self.0.remembered_gc_bytes.get() / KEPT_WORK);

        debits.saturating_sub(cycle_credits)
    }

    /// Estimate the amount of external memory that belongs to `gcs` objects, assuming that each Gc
    /// owns an even share of the external memory.
    #[inline]
    fn estimate_external(&self, gcs: usize, total_gcs: usize) -> usize {
        // Avoids a 64-bit division, which is slow on 32-bit systems.
        (self.0.total_external_bytes.get() / total_gcs).saturating_mul(gcs)
    }

    /// Call to mark that bytes have been externally allocated that are owned by an arena.
    ///
    /// This affects the GC pacing, marking external bytes as allocated will trigger allocation
    /// debt.
    #[inline]
    pub fn mark_external_allocation(&self, bytes: usize) {
        add(&self.0.total_external_bytes, bytes);
        add(&self.0.allocated_external_bytes, bytes);
    }

    /// Call to mark that bytes which have been marked as allocated with
    /// `Metrics::mark_external_allocation` have been since deallocated.
    ///
    /// This affects the GC pacing, marking external bytes as deallocated will reduce allocation
    /// debt.
    ///
    /// It is safe, but may result in unspecified behavior (such as very weird or non-existent gc
    /// pacing), if the amount of bytes marked for deallocation is greater than the number of bytes
    /// marked for allocation.
    #[inline]
    pub fn mark_external_deallocation(&self, bytes: usize) {
        sub(&self.0.total_external_bytes, bytes);
        add(&self.0.freed_external_bytes, bytes);
    }

    pub(crate) fn start_cycle(&self) {
        let pacing = self.0.pacing.get();
        let total_gcs = self.0.total_gcs.get();
        let wakeup_amount = if total_gcs == 0 {
            // If we have no live `Gc`s, then the root cannot possibly own any data, so we should
            // sleep for `min_sleep.`
            pacing.min_sleep
        } else {
            let remembered_size = self
                .0
                .remembered_gc_bytes
                .get()
                .saturating_add(self.estimate_external(self.0.remembered_gcs.get(), total_gcs));

            pacing
                .pause_factor
                .scale(remembered_size)
                .max(pacing.min_sleep)
        };

        self.0.wakeup_amount.set(wakeup_amount);
        self.0.allocated_gc_bytes.set(0);
        self.0.freed_gc_bytes.set(0);
        self.0.traced_gcs.set(0);
        self.0.traced_gc_bytes.set(0);
        self.0.remembered_gcs.set(0);
        self.0.remembered_gc_bytes.set(0);
        self.0.allocated_external_bytes.set(0);
        self.0.freed_external_bytes.set(0);
    }

    #[inline]
    pub(crate) fn mark_gc_allocated(&self, bytes: usize) {
        add(&self.0.total_gcs, 1);
        add(&self.0.total_gc_bytes, bytes);
        add(&self.0.allocated_gc_bytes, bytes);
    }

    /// Mark that a `Gc` allocation has changed size.
    #[inline]
    pub(crate) fn mark_gc_resized(&self, old_bytes: usize, new_bytes: usize) {
        add(&self.0.total_gc_bytes, new_bytes);
        sub(&self.0.total_gc_bytes, old_bytes);
        if new_bytes > old_bytes {
            add(&self.0.allocated_gc_bytes, new_bytes - old_bytes);
        } else {
            add(&self.0.freed_gc_bytes, old_bytes - new_bytes);
        }
    }

    #[inline]
    pub(crate) fn mark_gc_traced(&self, bytes: usize) {
        add(&self.0.traced_gcs, 1);
        add(&self.0.traced_gc_bytes, bytes);
    }

    #[inline]
    pub(crate) fn mark_gc_deallocated(&self, bytes: usize) {
        self.mark_gcs_deallocated(1, bytes);
    }

    #[inline]
    pub(crate) fn mark_gcs_deallocated(&self, count: usize, bytes: usize) {
        sub(&self.0.total_gcs, count);
        sub(&self.0.total_gc_bytes, bytes);
        add(&self.0.freed_gc_bytes, bytes);
    }

    #[inline]
    pub(crate) fn mark_gcs_remembered(&self, count: usize, bytes: usize) {
        add(&self.0.remembered_gcs, count);
        add(&self.0.remembered_gc_bytes, bytes);
    }

    #[inline]
    pub(crate) fn traced_gc_bytes(&self) -> usize {
        self.0.traced_gc_bytes.get()
    }

    /// The external memory that every object owns on average.
    pub(crate) fn external_share(&self) -> usize {
        self.estimate_external(1, self.0.total_gcs.get().max(1))
    }

    /// The credits for tracing objects in this cycle.
    #[inline]
    pub(crate) fn trace_credits(&self, external_share: usize) -> usize {
        let external = if external_share == 0 {
            0
        } else {
            external_share.saturating_mul(self.0.traced_gcs.get())
        };
        self.0.traced_gc_bytes.get().saturating_add(external)
    }
}

#[inline]
fn add(c: &Cell<usize>, v: usize) {
    c.set(c.get().saturating_add(v))
}

#[inline]
fn sub(c: &Cell<usize>, v: usize) {
    c.set(c.get().saturating_sub(v))
}

// Computes the `debit_factor` (aka, the amount that debits are multiplied by) from the
// `timing_factor` configured by the user. It should always be > 1.0.
//
// Debits count for `1.0 + 1.0 / timing_factor` times their actual value. This means that if
// `wakeup_amount` is 100KB, and `timing_factor` is 1.0, then it will take 100KB more allocation
// before the collector finishes a cycle... when the cycle_debits hit 100KB, the cycle_credits must
// be 200KB to get back to 0 debt, and since the total heap size is now 200KB, this is a full cycle.
//
// Lowering `timing_factor` makes the collector behave more like a stop-the-world collector, and
// raising it slows the collector down. This factor is configured this way because the lowest
// allowable value (0.0) is a sensible stop-the-world behavior, and higher (finite) values are
// slower but still valid. If `debit_factor` ended up being <= 1.0, then we could not be sure that
// collection would ever *finish*.
fn timing_to_debit_factor(timing_factor: f32) -> Factor {
    assert!(timing_factor >= 0.0);
    let factor = Factor::new(1.0 + 1.0 / timing_factor);
    Factor(factor.0.max(Factor::ONE + 1))
}
