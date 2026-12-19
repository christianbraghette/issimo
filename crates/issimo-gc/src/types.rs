use core::cell::Cell;
use core::marker::PhantomData;
use core::mem;
use core::ptr::{self, NonNull};

use crate::collect::Collect;

/// Size of a machine word, the allocation granularity of the heap.
pub(crate) const WORD: usize = mem::size_of::<usize>();

/// A stable, two word sized indirection cell for a heap block.
///
/// `Gc` pointers are pointers to a `Handle`, and the handle in turn points to the *body* of the
/// object. Handles never move, so when the collector moves a body it has exactly one pointer to
/// update, and it never needs to find (or be able to modify) the `Gc` pointers that refer to it.
#[repr(C)]
pub(crate) struct Handle {
    /// - live handle: the current address of the body.
    /// - dropped handle which still has weak pointers: the next dropped handle.
    /// - free handle: the next free handle.
    body: Cell<*mut u8>,
    /// Either a tagged pointer to a `CollectVtable`, or (for untyped buffers) the size of the body
    /// in words shifted left by `TAG_BITS`.
    ///
    /// - bits 0 & 1 for the current `GcColor`;
    /// - bit 2 for the `needs_trace` flag;
    /// - bit 3 for the `is_live` flag;
    /// - bit 4 for the `is_buffer` flag.
    ///
    /// Free handles always have a null `meta`.
    meta: Cell<*const CollectVtable>,
}

const TAG_BITS: u32 = 5;
const TAG_MASK: usize = (1 << TAG_BITS) - 1;
const COLOR_MASK: usize = 0x3;
const NEEDS_TRACE: usize = 0x4;
const LIVE: usize = 0x8;
const BUFFER: usize = 0x10;

/// The largest number of words that a single buffer may hold.
pub(crate) const MAX_BUFFER_WORDS: usize = usize::MAX >> (TAG_BITS + 1);

impl Handle {
    pub(crate) const fn free() -> Handle {
        Handle {
            body: Cell::new(ptr::null_mut()),
            meta: Cell::new(ptr::null()),
        }
    }
}

/// A type-erased pointer to a `Handle`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct GcBox(NonNull<Handle>);

impl GcBox {
    /// **SAFETY:** Must be a valid pointer to a `Handle` that outlives every use of this `GcBox`.
    #[inline(always)]
    pub(crate) unsafe fn from_handle(handle: NonNull<Handle>) -> Self {
        Self(handle)
    }

    #[inline(always)]
    pub(crate) fn as_handle(self) -> NonNull<Handle> {
        self.0
    }

    #[inline(always)]
    fn handle(&self) -> &Handle {
        unsafe { self.0.as_ref() }
    }

    #[inline(always)]
    pub(crate) fn body(&self) -> *mut u8 {
        self.handle().body.get()
    }

    #[inline(always)]
    pub(crate) fn set_body(&self, body: *mut u8) {
        self.handle().body.set(body)
    }

    /// Returns true if this handle is not currently in use.
    #[inline]
    pub(crate) fn is_free(&self) -> bool {
        self.handle().meta.get().is_null()
    }

    #[inline]
    pub(crate) fn set_free(&self) {
        self.handle().meta.set(ptr::null());
    }

    /// Make this a live, white handle for an object described by the given vtable.
    #[inline]
    pub(crate) fn init_object(&self, vtable: &'static CollectVtable, needs_trace: bool) {
        let tags = LIVE | if needs_trace { NEEDS_TRACE } else { 0 };
        self.handle()
            .meta
            .set((vtable as *const CollectVtable).map_addr(|a| a | tags));
    }

    /// Make this a live, white handle for an untyped buffer.
    #[inline]
    pub(crate) fn init_buffer(&self, words: usize) {
        debug_assert!(words <= MAX_BUFFER_WORDS);
        self.handle()
            .meta
            .set(ptr::without_provenance((words << TAG_BITS) | LIVE | BUFFER));
    }

    /// Change the recorded size of a buffer, keeping its color.
    #[inline]
    pub(crate) fn set_buffer_words(&self, words: usize) {
        debug_assert!(self.is_buffer() && words <= MAX_BUFFER_WORDS);
        let tags = self.tags();
        self.handle()
            .meta
            .set(ptr::without_provenance((words << TAG_BITS) | tags));
    }

    #[inline(always)]
    fn tags(&self) -> usize {
        self.handle().meta.get().addr() & TAG_MASK
    }

    #[inline(always)]
    fn update_tags(&self, mask: usize, tags: usize) {
        let meta = &self.handle().meta;
        meta.set(meta.get().map_addr(|a| (a & !mask) | tags));
    }

    /// Only valid for non-free handles that are not buffers.
    #[inline(always)]
    pub(crate) fn vtable(&self) -> &'static CollectVtable {
        debug_assert!(!self.is_free() && !self.is_buffer());
        // SAFETY: the vtable is stored in static memory, and is over-aligned so that all of the tag
        // bits are free.
        unsafe { &*self.handle().meta.get().map_addr(|a| a & !TAG_MASK) }
    }

    /// Returns the size and alignment of the body in bytes.
    ///
    /// The contents of the body must still be valid.
    #[inline]
    pub(crate) fn body_layout(&self) -> (usize, usize) {
        if self.is_buffer() {
            let words = self.handle().meta.get().addr() >> TAG_BITS;
            (words * WORD, WORD)
        } else {
            let vtable = self.vtable();
            let size = match vtable.dyn_size {
                None => vtable.size,
                // SAFETY: caller guarantees that the body is valid
                Some(dyn_size) => unsafe { dyn_size(self.body()) },
            };
            (size, vtable.align)
        }
    }

    /// The total memory used by this allocation: the body, its header, and the handle.
    #[inline]
    pub(crate) fn size_of_box(&self) -> usize {
        box_size(self.body_layout().0)
    }

    /// Traces the stored value.
    ///
    /// **SAFETY**: the value must be live and must not be a buffer.
    #[inline(always)]
    pub(crate) unsafe fn trace_value(&self, cc: &crate::Collection) {
        (self.vtable().trace_value)(self.body(), cc)
    }

    #[inline]
    pub(crate) fn color(&self) -> GcColor {
        match self.tags() & COLOR_MASK {
            0x0 => GcColor::White,
            0x1 => GcColor::WhiteWeak,
            0x2 => GcColor::Gray,
            _ => GcColor::Black,
        }
    }

    #[inline]
    pub(crate) fn set_color(&self, color: GcColor) {
        self.update_tags(
            COLOR_MASK,
            match color {
                GcColor::White => 0x0,
                GcColor::WhiteWeak => 0x1,
                GcColor::Gray => 0x2,
                GcColor::Black => 0x3,
            },
        );
    }

    #[inline]
    pub(crate) fn needs_trace(&self) -> bool {
        self.tags() & NEEDS_TRACE != 0
    }

    #[inline]
    pub(crate) fn is_buffer(&self) -> bool {
        self.tags() & BUFFER != 0
    }

    /// Determines whether the value has not been dropped yet.
    ///
    /// When we collect an object that still has outstanding weak pointers, its memory is released
    /// immediately and only the handle is kept (with this flag unset) until there are no more weak
    /// pointers remaining.
    #[inline]
    pub(crate) fn is_live(&self) -> bool {
        self.tags() & LIVE != 0
    }

    #[inline]
    pub(crate) fn set_dropped(&self) {
        self.update_tags(LIVE, 0);
    }
}

/// Total heap usage of an object whose body has the given size in bytes.
#[inline]
pub(crate) const fn box_size(body_size: usize) -> usize {
    (1 + body_size.div_ceil(WORD)) * WORD + mem::size_of::<Handle>()
}

/// Type-specific operations for GC'd values.
///
/// We use a custom vtable instead of `dyn Collect` for extra flexibility.
/// The type is over-aligned so that `Handle` can store flags into the LSBs of the vtable pointer.
#[repr(align(32))]
pub(crate) struct CollectVtable {
    pub(crate) size: usize,
    pub(crate) align: usize,
    /// If set, the size of the body depends on its contents.
    pub(crate) dyn_size: Option<unsafe fn(*const u8) -> usize>,
    /// Drops the value stored in the given body, or `None` if there is nothing to do.
    pub(crate) drop_value: Option<unsafe fn(*mut u8)>,
    /// Traces the value stored in the given body.
    pub(crate) trace_value: unsafe fn(*const u8, &crate::Collection),
}

const _: () = assert!(mem::align_of::<CollectVtable>() > TAG_MASK);

impl CollectVtable {
    /// Returns a vtable in static memory for the given type.
    #[inline(always)]
    pub(crate) fn of<T: Collect>() -> &'static Self {
        trait HasCollectVtable {
            const VTABLE: CollectVtable;
        }

        impl<T: Collect> HasCollectVtable for T {
            const VTABLE: CollectVtable = CollectVtable {
                size: mem::size_of::<T>(),
                align: mem::align_of::<T>(),
                dyn_size: None,
                drop_value: if mem::needs_drop::<T>() {
                    Some(|body| unsafe { ptr::drop_in_place(body as *mut T) })
                } else {
                    None
                },
                trace_value: |body, cc| unsafe { (*(body as *const T)).trace(cc) },
            };
        }

        &<T as HasCollectVtable>::VTABLE
    }

    /// Returns a vtable in static memory for the given dynamically sized type.
    #[inline(always)]
    pub(crate) fn of_dyn<T: crate::DynSized>() -> &'static Self {
        trait HasDynVtable {
            const VTABLE: CollectVtable;
        }

        impl<T: crate::DynSized> HasDynVtable for T {
            const VTABLE: CollectVtable = CollectVtable {
                size: 0,
                align: mem::align_of::<T>(),
                dyn_size: Some(|body| unsafe { T::size(body as *const T) }),
                // `DynSized` types are never dropped.
                drop_value: None,
                trace_value: |body, cc| unsafe { T::trace(body as *const T, cc) },
            };
        }

        &<T as HasDynVtable>::VTABLE
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub(crate) enum GcColor {
    /// An object that has not yet been reached by tracing (if we're in a tracing phase).
    ///
    /// During `Phase::Sweep`, we will free all white objects that existed *before* the start of the
    /// current `Phase::Sweep`. Objects allocated during `Phase::Sweep` will be white, but will not
    /// be freed.
    White,
    /// Like White, but for objects weakly reachable from a Black object.
    ///
    /// These objects drop their contents during `Phase::Sweep`, but their handle must stay
    /// allocated so that weak references can check the alive status.
    WhiteWeak,
    /// An object reachable from a Black object, but that has not yet been traced using
    /// `Collect::trace`. We also mark black objects as gray during `Phase::Mark` in response to
    /// a write barrier, so that we re-trace and find any objects newly reachable from the mutated
    /// object.
    Gray,
    /// An object that was reached during tracing. It will not be freed during `Phase::Sweep`. At
    /// the end of `Phase::Sweep`, all black objects will be reset to white.
    Black,
}

// Phantom type that holds a lifetime and ensures that it is invariant.
pub(crate) type Invariant<'a> = PhantomData<Cell<&'a ()>>;
