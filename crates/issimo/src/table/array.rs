use core::{mem, ops::Range, slice};

use issimo_gc::{metrics::MemoryError, Collect, Collection, GcVec, Mutation};

use crate::Value;

use super::packed::{self, Payload, Tag};

/// The array part of a table.
///
/// The types of all values are stored after their contents, so an element only needs 5 bytes on a 32-bit system.
pub(super) struct ValueArray<'gc> {
    /// The tags are in the unused capacity, directly after the last payload. There is always enough space for as
    /// many tags as there are payloads, and all of them are initialized.
    payloads: GcVec<'gc, Payload<'gc>>,
}

// SAFETY: all values are traced.
unsafe impl<'gc> Collect for ValueArray<'gc> {
    #[inline]
    fn trace(&self, cc: &Collection) {
        self.trace_buffer(cc);
        for (&tag, &payload) in self.tags().iter().zip(self.payloads.iter()) {
            // SAFETY: they belong to the same value.
            unsafe { packed::trace(tag, payload, cc) };
        }
    }
}

impl<'gc> ValueArray<'gc> {
    pub const fn new() -> Self {
        Self {
            payloads: GcVec::new(),
        }
    }

    /// Keep the memory of this array, but without tracing its elements.
    pub fn trace_buffer(&self, cc: &Collection) {
        self.payloads.trace_buffer(cc);
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.payloads.len()
    }

    #[inline]
    fn tags_ptr(&self) -> *mut Tag {
        // This is inside of the buffer, or directly after it if the length is zero.
        self.payloads.as_ptr().wrapping_add(self.len()).cast()
    }

    #[inline]
    fn tags(&self) -> &[Tag] {
        // SAFETY: there are always as many initialized tags as payloads.
        unsafe { slice::from_raw_parts(self.tags_ptr(), self.len()) }
    }

    #[inline]
    pub fn get(&self, index: usize) -> Option<Value<'gc>> {
        if index < self.len() {
            // SAFETY: the index is valid, and both belong to the same value.
            unsafe {
                let tag = *self.tags_ptr().add(index);
                Some(packed::unpack(tag, *self.payloads.as_ptr().add(index)))
            }
        } else {
            None
        }
    }

    /// Whether this element exists and is not nil.
    #[inline]
    pub fn is_present(&self, index: usize) -> bool {
        self.tags().get(index).is_some_and(|&tag| tag != Tag::Nil)
    }

    /// Change an element unless it is nil. Returns whether this was possible, or `None` if the index is too large.
    #[inline]
    pub fn replace_present(&mut self, index: usize, value: Value<'gc>) -> Option<bool> {
        if index >= self.len() {
            return None;
        }
        let (tag, payload) = packed::pack(value);
        // SAFETY: the index is valid, and nothing else can access the buffer.
        unsafe {
            let tag_ptr = self.tags_ptr().add(index);
            let is_present = *tag_ptr != Tag::Nil;
            if is_present {
                *tag_ptr = tag;
                *self.payloads.as_ptr().add(index) = payload;
            }
            Some(is_present)
        }
    }

    /// # Panics
    ///
    /// Panics if there is no element with this index.
    #[inline]
    pub fn set(&mut self, index: usize, value: Value<'gc>) {
        assert!(index < self.len());
        let (tag, payload) = packed::pack(value);
        // SAFETY: the index is valid, and nothing else can access the buffer.
        unsafe {
            *self.tags_ptr().add(index) = tag;
            *self.payloads.as_ptr().add(index) = payload;
        }
    }

    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = Value<'gc>> + '_ {
        let tags = self.tags().iter();
        // SAFETY: both belong to the same value.
        tags.zip(self.payloads.iter())
            .map(|(&tag, &payload)| unsafe { packed::unpack(tag, payload) })
    }

    /// Move the first element of the range to its end.
    pub fn rotate_left(&mut self, range: Range<usize>) {
        self.payloads[range.clone()].rotate_left(1);
        self.tags_mut()[range].rotate_left(1);
    }

    /// Move the last element of the range to its start.
    pub fn rotate_right(&mut self, range: Range<usize>) {
        self.payloads[range.clone()].rotate_right(1);
        self.tags_mut()[range].rotate_right(1);
    }

    fn tags_mut(&mut self) -> &mut [Tag] {
        // SAFETY: as in `tags`, and nothing else can access the buffer.
        unsafe { slice::from_raw_parts_mut(self.tags_ptr(), self.len()) }
    }

    /// Add nil values to the end. Nothing is changed if this returns an error, which is only possible if
    /// `unlimited` is not set.
    pub fn grow(
        &mut self,
        mc: &Mutation<'gc>,
        new_len: usize,
        unlimited: bool,
    ) -> Result<(), MemoryError> {
        let len = self.len();
        debug_assert!(new_len >= len);
        if new_len == len {
            return Ok(());
        }
        let capacity = new_len.saturating_add(new_len.div_ceil(mem::size_of::<Payload>()));
        let mut payloads = GcVec::new();
        if unlimited {
            payloads.set_capacity(mc, capacity);
        } else {
            payloads.try_set_capacity(mc, capacity)?;
        }
        // This does not allocate, because the capacity is larger.
        payloads.resize(mc, new_len, Payload::NIL);
        payloads[..len].copy_from_slice(&self.payloads);
        let new = Self { payloads };
        let tags = new.tags_ptr();
        // SAFETY: the capacity includes the space for all of the tags, and this is a different buffer.
        unsafe {
            tags.copy_from_nonoverlapping(self.tags_ptr(), len);
            for i in len..new_len {
                tags.add(i).write(Tag::Nil);
            }
        }
        mem::replace(self, new).payloads.free(mc);
        Ok(())
    }
}
