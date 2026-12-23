use core::{alloc::Layout, marker::PhantomData, ptr::NonNull};

use allocator_api2::{
    alloc::{AllocError, Allocator, Global},
    boxed, vec,
};

use crate::{
    collect::Collect,
    context::{Collection, Mutation},
    metrics::{MemoryError, Metrics},
    types::Invariant,
};

#[derive(Clone)]
pub struct MetricsAlloc<'gc, A = Global> {
    metrics: Metrics,
    allocator: A,
    _marker: Invariant<'gc>,
}

impl<'gc> MetricsAlloc<'gc> {
    #[inline]
    pub fn new(mc: &Mutation<'gc>) -> Self {
        Self::new_in(mc, Global)
    }

    /// `MetricsAlloc` is normally branded with the `'gc` branding lifetime to ensure that it is not
    /// placed in the wrong arena or used outside of the enclosing arena.
    ///
    /// This is actually completely artificial and only used as a lint: `issimo_gc::metrics::Metrics`
    /// has no lifetime at all. Therefore, we can safely provide a method that returns a
    /// `MetricsAlloc` with an arbitrary lifetime.
    ///
    /// NOTE: Use `MetricsAlloc::new` if at all possible, because it is harder to misuse.
    #[inline]
    pub fn from_metrics(metrics: Metrics) -> Self {
        Self::from_metrics_in(metrics, Global)
    }
}

impl<'gc, A> MetricsAlloc<'gc, A> {
    #[inline]
    pub fn new_in(mc: &Mutation<'gc>, allocator: A) -> Self {
        Self {
            metrics: mc.metrics().clone(),
            allocator,
            _marker: PhantomData,
        }
    }

    #[inline]
    pub fn from_metrics_in(metrics: Metrics, allocator: A) -> Self {
        Self {
            metrics,
            allocator,
            _marker: PhantomData,
        }
    }
}

/// Reserve space in a `Vec`, returns an error (without changing anything) if there is not enough
/// memory or if this would exceed the memory limit of the arena.
#[inline]
pub fn try_reserve<'gc, T, A: Allocator>(
    vec: &mut vec::Vec<T, MetricsAlloc<'gc, A>>,
    additional: usize,
) -> Result<(), MemoryError> {
    if additional <= vec.capacity() - vec.len() {
        return Ok(());
    }
    grow(vec, additional)
}

#[cold]
#[inline(never)]
fn grow<'gc, T, A: Allocator>(
    vec: &mut vec::Vec<T, MetricsAlloc<'gc, A>>,
    additional: usize,
) -> Result<(), MemoryError> {
    let metrics = vec.allocator().metrics.clone();
    let required = vec.len().saturating_add(additional);
    // Only grow geometrically if there is enough memory to do so.
    for capacity in [required.max(vec.capacity() + vec.capacity() / 2), required] {
        // The old buffer still exists while its contents are copied to the new one.
        let bytes = capacity.saturating_mul(core::mem::size_of::<T>());
        if metrics.check_memory_limit(bytes).is_ok()
            && vec.try_reserve_exact(capacity - vec.len()).is_ok()
        {
            return Ok(());
        }
    }
    Err(metrics.out_of_memory())
}

/// Reduce the capacity of a `Vec`, if there is enough memory to make a smaller copy of it.
pub fn try_shrink_to<'gc, T, A: Allocator + Clone>(
    vec: &mut vec::Vec<T, MetricsAlloc<'gc, A>>,
    capacity: usize,
) {
    let mut smaller = vec::Vec::new_in(vec.allocator().clone());
    let capacity = capacity.max(vec.len());
    if capacity < vec.capacity() && smaller.try_reserve_exact(capacity).is_ok() {
        smaller.append(vec);
        *vec = smaller;
    }
}

unsafe impl<'gc, A: Allocator> Allocator for MetricsAlloc<'gc, A> {
    #[inline]
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let ptr = self.allocator.allocate(layout)?;
        self.metrics.mark_external_allocation(layout.size());
        Ok(ptr)
    }

    #[inline]
    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        self.metrics.mark_external_deallocation(layout.size());
        self.allocator.deallocate(ptr, layout);
    }

    #[inline]
    fn allocate_zeroed(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let ptr = self.allocator.allocate_zeroed(layout)?;
        self.metrics.mark_external_allocation(layout.size());
        Ok(ptr)
    }

    #[inline]
    unsafe fn grow(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        let ptr = self.allocator.grow(ptr, old_layout, new_layout)?;
        self.metrics
            .mark_external_allocation(new_layout.size() - old_layout.size());
        Ok(ptr)
    }

    #[inline]
    unsafe fn grow_zeroed(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        let ptr = self.allocator.grow_zeroed(ptr, old_layout, new_layout)?;
        self.metrics
            .mark_external_allocation(new_layout.size() - old_layout.size());
        Ok(ptr)
    }

    #[inline]
    unsafe fn shrink(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        let ptr = self.allocator.shrink(ptr, old_layout, new_layout)?;
        self.metrics
            .mark_external_deallocation(old_layout.size() - new_layout.size());
        Ok(ptr)
    }
}

unsafe impl<'gc, A: 'static> Collect for MetricsAlloc<'gc, A> {
    #[inline]
    fn needs_trace() -> bool {
        false
    }
}

unsafe impl Collect for Global {
    #[inline]
    fn needs_trace() -> bool {
        false
    }
}

unsafe impl<T: Collect + ?Sized, A: Collect + Allocator> Collect for boxed::Box<T, A> {
    #[inline]
    fn trace(&self, cc: &Collection) {
        boxed::Box::allocator(self).trace(cc);
        cc.count_external(core::mem::size_of_val::<T>(self));
        (**self).trace(cc)
    }
}

unsafe impl<T: Collect, A: Collect + Allocator> Collect for vec::Vec<T, A> {
    #[inline]
    fn needs_trace() -> bool {
        T::needs_trace() || A::needs_trace()
    }

    #[inline]
    fn trace(&self, cc: &Collection) {
        self.allocator().trace(cc);
        cc.count_external(self.capacity() * core::mem::size_of::<T>());
        for v in self {
            v.trace(cc);
        }
    }
}
