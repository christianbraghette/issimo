use core::{mem, slice};

use crate::{
    collect::Collect,
    context::{Collection, Mutation},
    heap::Policy,
    metrics::MemoryError,
    Gc,
};

/// A header for an object whose size is only known at runtime, and is stored in the object itself.
///
/// This can be used to have variable length data directly after the header without needing another
/// allocation. A `Gc<T>` to a `DynSized` type is still a thin pointer.
///
/// The contents of these objects are never dropped.
///
/// # Safety
///
/// - `size` must return the size in bytes that the object was allocated with, for as long as the
///   object exists. It must be at least the size of `Self`.
/// - `trace` must trace all held `Gc` pointers, as in [`Collect::trace`].
/// - The object may be moved in memory (by copying `size` bytes) between arena mutations.
pub unsafe trait DynSized: Sized {
    unsafe fn size(this: *const Self) -> usize;

    #[inline]
    fn needs_trace() -> bool {
        true
    }

    #[inline]
    unsafe fn trace(_this: *const Self, _cc: &Collection) {}
}

impl<'gc, T: DynSized + 'gc> Gc<'gc, T> {
    /// Allocate a new object with a dynamic size.
    ///
    /// # Safety
    ///
    /// `init` is called with a pointer to `size` bytes of uninitialized memory which is correctly
    /// aligned for a `T`. It must initialize a valid object, for which [`DynSized::size`] returns
    /// the same `size`.
    #[inline]
    pub unsafe fn new_dyn(mc: &Mutation<'gc>, size: usize, init: impl FnOnce(*mut T)) -> Self {
        debug_assert!(size >= mem::size_of::<T>());
        match mc.allocate_dyn(size, Policy::Must, init) {
            Ok(gc_box) => Gc::from_box(gc_box),
            Err(_) => unreachable!(),
        }
    }

    /// Like [`Gc::new_dyn`], but returns an error if there is not enough memory.
    ///
    /// # Safety
    ///
    /// The same as [`Gc::new_dyn`].
    #[inline]
    pub unsafe fn try_new_dyn(
        mc: &Mutation<'gc>,
        size: usize,
        init: impl FnOnce(*mut T),
    ) -> Result<Self, MemoryError> {
        debug_assert!(size >= mem::size_of::<T>());
        Ok(Gc::from_box(mc.allocate_dyn(size, Policy::Try, init)?))
    }
}

/// A `DynSized` object with a fixed header, followed by a slice.
#[repr(C)]
pub struct Tail<H, T> {
    head: H,
    len: usize,
    tail: [T; 0],
}

unsafe impl<H: Collect + Copy, T: Collect + Copy> DynSized for Tail<H, T> {
    #[inline]
    unsafe fn size(this: *const Self) -> usize {
        Self::size_for((*this).len)
    }

    #[inline]
    fn needs_trace() -> bool {
        H::needs_trace() || T::needs_trace()
    }

    unsafe fn trace(this: *const Self, cc: &Collection) {
        (*this).head.trace(cc);
        if T::needs_trace() {
            for v in slice::from_raw_parts(&raw const (*this).tail as *const T, (*this).len) {
                v.trace(cc);
            }
        }
    }
}

impl<H, T> Tail<H, T> {
    #[inline]
    fn size_for(len: usize) -> usize {
        // Not rounded up to the alignment of `Self`, since nothing is ever placed after this.
        let size = mem::size_of::<T>()
            .checked_mul(len)
            .and_then(|s| s.checked_add(mem::offset_of!(Self, tail)))
            .expect("allocation too large");
        size.max(mem::size_of::<Self>())
    }

    #[inline]
    pub fn head(&self) -> &H {
        &self.head
    }
}

impl<'gc, H, T> Gc<'gc, Tail<H, T>>
where
    H: Collect + Copy + 'gc,
    T: Collect + Copy + 'gc,
{
    pub fn new_tail(
        mc: &Mutation<'gc>,
        head: H,
        tail: impl ExactSizeIterator<Item = T>,
    ) -> Gc<'gc, Tail<H, T>> {
        let len = tail.len();
        // SAFETY: We initialize the head, and exactly `len` elements after it. If the iterator panics
        // or is too short then the object is never used.
        unsafe {
            Gc::new_dyn(mc, Tail::<H, T>::size_for(len), |ptr: *mut Tail<H, T>| {
                let data = &raw mut (*ptr).tail as *mut T;
                let mut count = 0;
                for v in tail.take(len) {
                    data.add(count).write(v);
                    count += 1;
                }
                assert!(count == len, "iterator has returned an incorrect length");
                (&raw mut (*ptr).head).write(head);
                (&raw mut (*ptr).len).write(len);
            })
        }
    }

    #[inline]
    pub fn tail(self) -> &'gc [T] {
        let ptr = Gc::as_ptr(self);
        // SAFETY: a `Tail` can only be created by `new_tail` (and can't be moved out of the `Gc`), so
        // there are always `len` valid elements.
        unsafe { slice::from_raw_parts(&raw const (*ptr).tail as *const T, (*ptr).len) }
    }
}
