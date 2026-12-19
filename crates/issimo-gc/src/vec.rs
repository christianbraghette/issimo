use core::{
    fmt,
    marker::PhantomData,
    mem,
    ops::{Deref, DerefMut},
    ptr::NonNull,
    slice,
};

use crate::{
    collect::Collect,
    context::{Collection, Mutation},
    heap::Policy,
    metrics::MemoryError,
    types::{GcBox, Invariant, MAX_BUFFER_WORDS, WORD},
};

/// A growable array whose buffer is stored in the garbage collected heap.
///
/// Compared to a normal `Vec` (or to one which uses `MetricsAlloc`), the buffer can be moved by the
/// collector, so it does not cause memory fragmentation. It also doesn't need to hold on to an
/// allocator. In exchange, all methods which can allocate require a `&Mutation`.
///
/// A `GcVec` is the unique owner of its buffer. It does not need to be dropped: the buffer is
/// collected as soon as the `GcVec` is not reachable anymore.
///
/// In the same way as for `Gc` pointers, a `GcVec` which is stored inside of a `Gc` can only be
/// modified after a write barrier on the parent object. This is enforced by the usual types, like
/// [`RefLock`](crate::RefLock).
pub struct GcVec<'gc, T> {
    buffer: Option<GcBox>,
    len: usize,
    _marker: PhantomData<(Invariant<'gc>, T)>,
}

unsafe impl<'gc, T: Collect + Copy> Collect for GcVec<'gc, T> {
    #[inline]
    fn trace(&self, cc: &Collection) {
        if let Some(buffer) = self.buffer {
            cc.trace_buffer(buffer);
            if T::needs_trace() {
                for v in self.as_slice() {
                    v.trace(cc);
                }
            }
        }
    }
}

impl<'gc, T: Collect + Copy> GcVec<'gc, T> {
    /// Keep the memory of this vector, but without tracing its elements.
    ///
    /// This is for collections with weak references. All elements that contain any pointer to a dead object
    /// must be removed before the next sweep begins.
    #[inline]
    pub fn trace_buffer(&self, cc: &Collection) {
        if let Some(buffer) = self.buffer {
            cc.trace_buffer(buffer);
        }
    }
}

impl<'gc, T> GcVec<'gc, T> {
    const CHECK: () = {
        assert!(mem::size_of::<T>() != 0, "zero sized types are unsupported");
        assert!(
            mem::align_of::<T>() <= WORD,
            "over-aligned types are unsupported"
        );
        assert!(!mem::needs_drop::<T>());
    };

    fn words_for(capacity: usize) -> Option<usize> {
        let words = capacity.checked_mul(mem::size_of::<T>())?.div_ceil(WORD);
        (words <= MAX_BUFFER_WORDS).then_some(words)
    }

    /// Create an empty `GcVec`, this does not allocate.
    #[inline]
    pub const fn new() -> Self {
        let () = Self::CHECK;
        Self {
            buffer: None,
            len: 0,
            _marker: PhantomData,
        }
    }

    pub fn with_capacity(mc: &Mutation<'gc>, capacity: usize) -> Self {
        let mut this = Self::new();
        this.set_capacity(mc, capacity);
        this
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        match self.buffer {
            Some(buffer) => buffer.body_layout().0 / mem::size_of::<T>(),
            None => 0,
        }
    }

    /// Returns a pointer to the buffer, which has space for [`GcVec::capacity`] elements.
    ///
    /// It is only valid until the end of the current arena mutation, or until the capacity is changed. Elements
    /// after the length may be uninitialized, but they are moved together with the others by the collector.
    #[inline]
    pub fn as_ptr(&self) -> *mut T {
        match self.buffer {
            Some(buffer) => buffer.body() as *mut T,
            None => NonNull::dangling().as_ptr(),
        }
    }

    #[inline]
    pub fn as_slice(&self) -> &[T] {
        // SAFETY: the first `len` elements are always initialized, and buffers can only be moved by
        // the collector (which can't run while there are any references) or by `&mut self` methods.
        unsafe { slice::from_raw_parts(self.as_ptr(), self.len) }
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        // SAFETY: as above, and we are the unique owner of the buffer.
        unsafe { slice::from_raw_parts_mut(self.as_ptr(), self.len) }
    }

    /// Reallocate the buffer to have space for `capacity` elements, which can't be less than the
    /// current length.
    ///
    /// The resulting capacity may be slightly larger due to rounding.
    pub fn set_capacity(&mut self, mc: &Mutation<'gc>, capacity: usize) {
        Self::words_for(capacity).expect("capacity overflow");
        let result = self.set_capacity_with(mc, capacity, Policy::Must);
        debug_assert!(result.is_ok());
    }

    /// Like [`GcVec::set_capacity`], but returns an error (without changing anything) if there is
    /// not enough memory.
    pub fn try_set_capacity(
        &mut self,
        mc: &Mutation<'gc>,
        capacity: usize,
    ) -> Result<(), MemoryError> {
        self.set_capacity_with(mc, capacity, Policy::Try)
    }

    fn set_capacity_with(
        &mut self,
        mc: &Mutation<'gc>,
        capacity: usize,
        policy: Policy,
    ) -> Result<(), MemoryError> {
        assert!(capacity >= self.len);
        let words = Self::words_for(capacity).ok_or_else(|| mc.metrics().out_of_memory())?;
        match self.buffer {
            None if words == 0 => {}
            None => self.buffer = Some(mc.allocate_buffer(words, policy)?),
            Some(buffer) if words == 0 => {
                self.buffer = None;
                // SAFETY: we are the only owner of the buffer.
                unsafe { mc.free_buffer(buffer) };
            }
            // SAFETY: we are the only owner of the buffer, and `len` fits in the capacity.
            Some(buffer) => unsafe {
                mc.resize_buffer(buffer, self.len * mem::size_of::<T>(), words, policy)?;
            },
        }
        Ok(())
    }

    /// Make sure that there is space for at least `additional` more elements.
    ///
    /// This grows the capacity geometrically, use [`GcVec::set_capacity`] to have an exact one.
    #[inline]
    pub fn reserve(&mut self, mc: &Mutation<'gc>, additional: usize) {
        let required = self.len.checked_add(additional).expect("capacity overflow");
        let capacity = self.capacity();
        if required > capacity {
            self.set_capacity(mc, required.max(capacity + capacity / 2).max(4));
        }
    }

    #[inline]
    pub fn push(&mut self, mc: &Mutation<'gc>, value: T) {
        self.reserve(mc, 1);
        // SAFETY: we have just reserved space for this element.
        unsafe { self.as_ptr().add(self.len).write(value) };
        self.len += 1;
    }

    #[inline]
    pub fn truncate(&mut self, len: usize) {
        self.len = self.len.min(len);
    }

    #[inline]
    pub fn clear(&mut self) {
        self.len = 0;
    }

    /// Immediately release the memory used by the buffer, without waiting for the collector.
    pub fn free(mut self, mc: &Mutation<'gc>) {
        self.len = 0;
        self.set_capacity(mc, 0);
    }
}

impl<'gc, T: Copy> GcVec<'gc, T> {
    #[inline]
    pub fn pop(&mut self) -> Option<T> {
        let last = self.as_slice().last().copied()?;
        self.len -= 1;
        Some(last)
    }

    /// Create a `GcVec` with the exact capacity required by the given slice.
    pub fn from_slice(mc: &Mutation<'gc>, values: &[T]) -> Self {
        Self::from_iter(mc, values.iter().copied())
    }

    /// Create a `GcVec` with the exact capacity required by the given iterator.
    pub fn from_iter(mc: &Mutation<'gc>, values: impl ExactSizeIterator<Item = T>) -> Self {
        let mut this = Self::with_capacity(mc, values.len());
        for value in values {
            this.push(mc, value);
        }
        this
    }

    /// Change the length, using the given value for all new elements. If this requires a new buffer,
    /// it will have the exact required capacity.
    pub fn resize(&mut self, mc: &Mutation<'gc>, len: usize, value: T) {
        if len > self.capacity() {
            self.set_capacity(mc, len);
        }
        self.resize_in_place(len, value);
    }

    /// Like [`GcVec::resize`], but returns an error (without changing anything) if there is not
    /// enough memory.
    pub fn try_resize(
        &mut self,
        mc: &Mutation<'gc>,
        len: usize,
        value: T,
    ) -> Result<(), MemoryError> {
        if len > self.capacity() {
            self.try_set_capacity(mc, len)?;
        }
        self.resize_in_place(len, value);
        Ok(())
    }

    fn resize_in_place(&mut self, len: usize, value: T) {
        while self.len < len {
            // SAFETY: there is space for `len` elements.
            unsafe { self.as_ptr().add(self.len).write(value) };
            self.len += 1;
        }
        self.len = len;
    }
}

impl<'gc, T> Default for GcVec<'gc, T> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<'gc, T> Deref for GcVec<'gc, T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<'gc, T> DerefMut for GcVec<'gc, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<'gc, T: fmt::Debug> fmt::Debug for GcVec<'gc, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_slice().fmt(f)
    }
}
