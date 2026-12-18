//! The compacting heap.
//!
//! Memory is organized so that it stays unfragmented on systems with very little of it:
//!
//! - *Small* blocks are bump allocated in fixed size chunks. While sweeping, live blocks are slid
//!   towards the start of the heap over the space left by dead ones, and the chunks that become
//!   empty are immediately given back to the global allocator.
//! - *Large* blocks (and over-aligned ones) are individually allocated with the global allocator
//!   and are never moved by the collector.
//!
//! Every block is preceded by a one word header which points back to its [`Handle`]. As all `Gc`
//! pointers point to the handle and not to the block, moving a block only needs one pointer update.
//! This makes compaction a part of the normal incremental sweep: it can be paused after any block.
//!
//! # Chunk layout
//!
//! A chunk is always *walkable* from its start to its `top`. It contains a sequence of:
//! - blocks: `[handle pointer] [body, padded to a word]`.
//! - holes: `[(size in words << 1) | 1] [unused words]`. These are the remains of freed blocks, or
//!   padding required for alignment.

use alloc::{
    alloc::{alloc, dealloc, handle_alloc_error, realloc},
    vec::Vec,
};
use core::{
    alloc::Layout,
    mem,
    ptr::{self, NonNull},
};

use crate::{
    metrics::{MemoryError, Metrics},
    types::{box_size, CollectVtable, GcBox, GcColor, Handle, WORD},
};

/// The size of a chunk of small blocks.
pub(crate) const CHUNK_BYTES: usize = 1024 * WORD;
/// Bodies larger than this are allocated separately. This also bounds the space wasted at the end
/// of every chunk.
const MAX_SMALL_BYTES: usize = CHUNK_BYTES / 4;
/// Bodies with a larger alignment than this are allocated separately.
const MAX_SMALL_ALIGN: usize = 16;
const CHUNK_LAYOUT: Layout = match Layout::from_size_align(CHUNK_BYTES, 8) {
    Ok(layout) => layout,
    Err(_) => panic!(),
};

/// Handles are allocated in groups of this size.
const SEGMENT_HANDLES: usize = 64;
type Segment = [Handle; SEGMENT_HANDLES];

type Header = *mut Handle;

/// After a successful call to [`Heap::ensure_headroom`] there is at least enough space for this many
/// bytes of small blocks, and for this many handles.
const HEADROOM_BYTES: usize = CHUNK_BYTES / 4;
const HEADROOM_HANDLES: usize = SEGMENT_HANDLES / 2;

/// What to do if there is not enough memory.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub(crate) enum Policy {
    /// Return an error, also if the memory limit would be exceeded.
    Try,
    /// Ignore the limit, and call the allocation error handler if the global allocator fails. This
    /// never returns an error.
    Must,
}

/// Allocate memory for the heap with the global allocator.
fn system_alloc(
    metrics: &Metrics,
    layout: Layout,
    policy: Policy,
) -> Result<NonNull<u8>, MemoryError> {
    debug_assert!(layout.size() > 0);
    if policy == Policy::Try {
        metrics.check_memory_limit(layout.size())?;
    }
    // SAFETY: all of our layouts have a non-zero size
    match NonNull::new(unsafe { alloc(layout) }) {
        Some(ptr) => {
            metrics.mark_heap_grown(layout.size());
            Ok(ptr)
        }
        None if policy == Policy::Must => handle_alloc_error(layout),
        None => Err(metrics.out_of_memory()),
    }
}

/// SAFETY: must have been allocated by `system_alloc` with the same layout.
unsafe fn system_dealloc(metrics: &Metrics, ptr: *mut u8, layout: Layout) {
    metrics.mark_heap_shrunk(layout.size());
    dealloc(ptr, layout);
}

#[inline]
const fn is_large(size: usize, align: usize) -> bool {
    size > MAX_SMALL_BYTES || align > MAX_SMALL_ALIGN
}

#[inline]
const fn block_bytes(body_size: usize) -> usize {
    (1 + body_size.div_ceil(WORD)) * WORD
}

/// Write the header of a hole.
#[inline]
unsafe fn write_hole(at: *mut u8, bytes: usize) {
    debug_assert!(bytes >= WORD && bytes % WORD == 0);
    (at as *mut Header).write(ptr::without_provenance_mut((bytes / WORD) << 1 | 1));
}

enum Block {
    Hole { bytes: usize },
    Used(GcBox),
}

#[inline]
unsafe fn read_block(at: *mut u8) -> Block {
    let header = (at as *mut Header).read();
    if header.addr() & 1 == 1 {
        Block::Hole {
            bytes: (header.addr() >> 1) * WORD,
        }
    } else {
        Block::Used(GcBox::from_handle(NonNull::new_unchecked(header)))
    }
}

/// Returns the padding required before a block header placed at `at` to align the body after it.
#[inline]
fn padding(at: *mut u8, align: usize) -> usize {
    if align <= WORD {
        0
    } else {
        (at.addr() + WORD).wrapping_neg() & (align - 1)
    }
}

/// Recover the handle of an object from a pointer to its body.
///
/// SAFETY: `body` must be the pointer to the body of a live object.
#[inline]
pub(crate) unsafe fn handle_of_body(body: *const u8) -> GcBox {
    GcBox::from_handle(NonNull::new_unchecked(
        (body as *const Header).sub(1).read(),
    ))
}

struct Chunk {
    base: NonNull<u8>,
    top: usize,
}

impl Chunk {
    #[inline]
    fn at(&self, offset: usize) -> *mut u8 {
        debug_assert!(offset <= CHUNK_BYTES);
        // SAFETY: offset is inside (or one past the end) of our allocation
        unsafe { self.base.as_ptr().add(offset) }
    }
}

/// Precedes the body of a large block. The block header is the last field, so that it can be found
/// in the same way as for small blocks.
#[repr(C)]
struct LargeHeader {
    prev: Option<NonNull<LargeHeader>>,
    next: Option<NonNull<LargeHeader>>,
    header: Header,
}

/// Returns the layout of a large allocation, and the offset of the body inside it.
fn large_layout(size: usize, align: usize) -> (Layout, usize) {
    Layout::from_size_align(size, align)
        .and_then(|body| Layout::new::<LargeHeader>().extend(body))
        .expect("allocation too large")
}

#[inline]
unsafe fn large_of_body(body: *mut u8) -> NonNull<LargeHeader> {
    NonNull::new_unchecked((body as *mut LargeHeader).sub(1))
}

#[inline]
unsafe fn body_of_large(large: NonNull<LargeHeader>) -> *mut u8 {
    large.as_ptr().add(1) as *mut u8
}

#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
struct Position {
    chunk: usize,
    offset: usize,
}

const START: Position = Position {
    chunk: 0,
    offset: 0,
};

struct Sweep {
    /// The next small block to process.
    src: Position,
    /// Where to move the next surviving small block. Always in the same chunk as `src`, or in the
    /// one immediately preceding it.
    dst: Position,
    /// The end of the small blocks that existed when the sweep started. Everything from here was
    /// allocated during the sweep, and is never dead.
    limit: Position,
    small_done: bool,
    /// The next large block to process. New large blocks are added to the front of the list, so this
    /// will never reach them.
    large: Option<NonNull<LargeHeader>>,
    /// Handles which were already dropped when the sweep started.
    dropped: Option<GcBox>,
}

/// The contents of a collected object, which still have to be dropped.
#[must_use]
pub(crate) struct Dead {
    body: *mut u8,
    vtable: Option<&'static CollectVtable>,
    large: Option<(NonNull<u8>, Layout)>,
}

impl Dead {
    /// SAFETY: must be called before any other use of the heap which returned this.
    #[inline]
    pub(crate) unsafe fn drop_value(self, metrics: &Metrics) {
        // If dropping the value panics then we leak the memory, which is always safe.
        if let Some(vtable) = self.vtable {
            (vtable.drop_value)(self.body);
        }
        if let Some((ptr, layout)) = self.large {
            system_dealloc(metrics, ptr.as_ptr(), layout);
        }
    }
}

pub(crate) enum SweepStep {
    /// Everything has been swept.
    Done,
    /// Did some bookkeeping.
    Continue,
    /// A live object with the given size has been kept.
    Kept(usize),
    /// A dead object with the given size has been removed.
    Freed(usize, Dead),
}

pub(crate) struct Heap {
    metrics: Metrics,
    chunks: Vec<Chunk>,
    /// An empty chunk which will be used as soon as the last one is full.
    spare: Option<NonNull<u8>>,
    large: Option<NonNull<LargeHeader>>,

    segments: Vec<NonNull<Segment>>,
    free_handles: Option<GcBox>,
    free_handle_count: usize,

    /// Handles of dropped objects which may still have weak pointers pointing to them.
    dropped: Option<GcBox>,

    sweep: Option<Sweep>,
}

impl Heap {
    pub(crate) fn new(metrics: Metrics) -> Self {
        Self {
            metrics,
            chunks: Vec::new(),
            spare: None,
            large: None,
            segments: Vec::new(),
            free_handles: None,
            free_handle_count: 0,
            dropped: None,
            sweep: None,
        }
    }

    /// The amount of memory requested from the global allocator for chunks and handles. This does
    /// not include large blocks.
    pub(crate) fn reserved(&self) -> usize {
        (self.chunks.len() + self.spare.is_some() as usize) * CHUNK_BYTES
            + self.segments.len() * mem::size_of::<Segment>()
    }

    // Handles

    fn alloc_segment(&mut self, policy: Policy) -> Result<(), MemoryError> {
        if self.segments.try_reserve(1).is_err() && policy == Policy::Try {
            return Err(self.metrics.out_of_memory());
        }
        let segment =
            system_alloc(&self.metrics, Layout::new::<Segment>(), policy)?.cast::<Segment>();
        // SAFETY: allocated with the layout of a `Segment`
        unsafe { segment.write([const { Handle::free() }; SEGMENT_HANDLES]) };
        self.segments.push(segment);
        self.link_segment(segment);
        Ok(())
    }

    fn alloc_handle(&mut self, policy: Policy) -> Result<GcBox, MemoryError> {
        if self.free_handles.is_none() {
            self.alloc_segment(policy)?;
        }
        let gc_box = self.free_handles.unwrap();
        // SAFETY: free handles are always linked
        self.free_handles = unsafe { decode_link(gc_box.body()) };
        self.free_handle_count -= 1;
        Ok(gc_box)
    }

    /// Add all of the free handles in this segment to the free list.
    fn link_segment(&mut self, segment: NonNull<Segment>) {
        for i in (0..SEGMENT_HANDLES).rev() {
            let gc_box = segment_handle(segment, i);
            if gc_box.is_free() {
                self.free_handle(gc_box);
            }
        }
    }

    fn free_handle(&mut self, gc_box: GcBox) {
        gc_box.set_free();
        gc_box.set_body(encode_link(self.free_handles));
        self.free_handles = Some(gc_box);
        self.free_handle_count += 1;
    }

    unsafe fn free_segment(&self, segment: NonNull<Segment>) {
        system_dealloc(
            &self.metrics,
            segment.as_ptr() as *mut u8,
            Layout::new::<Segment>(),
        );
    }

    /// Give segments which only have free handles back to the allocator.
    fn trim_handles(&mut self) {
        // Always leave one segment worth of free handles, to not release a segment that is going to
        // be immediately needed again.
        if self.free_handle_count < 2 * SEGMENT_HANDLES {
            return;
        }

        self.free_handles = None;
        self.free_handle_count = 0;
        let mut segments = mem::take(&mut self.segments);
        segments.retain(|&segment| {
            let is_unused = (0..SEGMENT_HANDLES).all(|i| segment_handle(segment, i).is_free());
            if is_unused && self.free_handle_count >= SEGMENT_HANDLES {
                // SAFETY: we are rebuilding the free list without any of these handles.
                unsafe { self.free_segment(segment) };
                false
            } else {
                self.link_segment(segment);
                true
            }
        });
        self.segments = segments;
    }

    pub(crate) fn handle_capacity(&self) -> usize {
        self.segments.len() * SEGMENT_HANDLES
    }

    /// Get any handle (which may be free) by index.
    pub(crate) fn handle_at(&self, index: usize) -> GcBox {
        segment_handle(
            self.segments[index / SEGMENT_HANDLES],
            index % SEGMENT_HANDLES,
        )
    }

    // Allocation

    /// Make sure that there is some memory immediately available for small objects, so that the next
    /// ones can be allocated without checking for errors.
    #[inline]
    pub(crate) fn ensure_headroom(&mut self) -> Result<(), MemoryError> {
        if !self.has_room(HEADROOM_BYTES) || self.free_handle_count < HEADROOM_HANDLES {
            self.add_headroom()
        } else {
            Ok(())
        }
    }

    #[cold]
    fn add_headroom(&mut self) -> Result<(), MemoryError> {
        if !self.has_room(HEADROOM_BYTES) {
            self.spare = Some(system_alloc(&self.metrics, CHUNK_LAYOUT, Policy::Try)?);
        }
        if self.free_handle_count < HEADROOM_HANDLES {
            self.alloc_segment(Policy::Try)?;
        }
        Ok(())
    }

    #[inline]
    fn has_room(&self, bytes: usize) -> bool {
        self.spare.is_some()
            || self
                .chunks
                .last()
                .is_some_and(|c| CHUNK_BYTES - c.top >= bytes)
    }

    /// Allocate memory for an object. The returned handle has a valid body pointer, but is otherwise
    /// uninitialized (and must be initialized before any other use of the heap).
    pub(crate) fn allocate(
        &mut self,
        size: usize,
        align: usize,
        policy: Policy,
    ) -> Result<GcBox, MemoryError> {
        let gc_box = self.alloc_handle(policy)?;
        match self.allocate_body(gc_box, size, align, policy) {
            Ok(body) => {
                gc_box.set_body(body);
                Ok(gc_box)
            }
            Err(err) => {
                self.free_handle(gc_box);
                Err(err)
            }
        }
    }

    fn allocate_body(
        &mut self,
        gc_box: GcBox,
        size: usize,
        align: usize,
        policy: Policy,
    ) -> Result<*mut u8, MemoryError> {
        if is_large(size, align) {
            return self.allocate_large(gc_box, size, align, policy);
        }

        let bytes = block_bytes(size);
        loop {
            if let Some(chunk) = self.chunks.last_mut() {
                let pad = padding(chunk.at(chunk.top), align);
                if chunk.top + pad + bytes <= CHUNK_BYTES {
                    // SAFETY: we have just checked that this fits in the chunk
                    unsafe {
                        if pad > 0 {
                            write_hole(chunk.at(chunk.top), pad);
                        }
                        let block = chunk.at(chunk.top + pad);
                        chunk.top += pad + bytes;
                        (block as *mut Header).write(gc_box.as_handle().as_ptr());
                        return Ok(block.add(WORD));
                    }
                }
            }

            if self.chunks.try_reserve(1).is_err() && policy == Policy::Try {
                return Err(self.metrics.out_of_memory());
            }
            let base = match self.spare.take() {
                Some(spare) => spare,
                None => system_alloc(&self.metrics, CHUNK_LAYOUT, policy)?,
            };
            self.chunks.push(Chunk { base, top: 0 });
        }
    }

    fn allocate_large(
        &mut self,
        gc_box: GcBox,
        size: usize,
        align: usize,
        policy: Policy,
    ) -> Result<*mut u8, MemoryError> {
        let (layout, offset) = large_layout(size, align);
        let ptr = system_alloc(&self.metrics, layout, policy)?.as_ptr();
        // SAFETY: the layout contains the header and the body
        unsafe {
            let body = ptr.add(offset);
            let large = large_of_body(body);
            large.as_ptr().write(LargeHeader {
                prev: None,
                next: self.large,
                header: gc_box.as_handle().as_ptr(),
            });
            if let Some(next) = self.large {
                (*next.as_ptr()).prev = Some(large);
            }
            self.large = Some(large);
            Ok(body)
        }
    }

    unsafe fn unlink_large(&mut self, large: NonNull<LargeHeader>) {
        let (prev, next) = ((*large.as_ptr()).prev, (*large.as_ptr()).next);
        match prev {
            Some(prev) => (*prev.as_ptr()).next = next,
            None => self.large = next,
        }
        if let Some(next) = next {
            (*next.as_ptr()).prev = prev;
        }
        if let Some(sweep) = &mut self.sweep {
            if sweep.large == Some(large) {
                sweep.large = next;
            }
        }
    }

    /// If the block with this body is the last one in the heap and it can be freely resized, returns
    /// the offset of the block inside the last chunk.
    fn resizable_tip(&self, body: *mut u8, size: usize) -> Option<usize> {
        // While sweeping, positions inside of the chunks must stay stable.
        if self.sweep.is_some() {
            return None;
        }
        let chunk = self.chunks.last()?;
        let offset = chunk.top.checked_sub(block_bytes(size))?;
        (chunk.at(offset).addr() + WORD == body.addr()).then_some(offset)
    }

    /// SAFETY: the block will be freed, so it must not be used anymore.
    unsafe fn free_body(&mut self, body: *mut u8, size: usize, align: usize) {
        if is_large(size, align) {
            self.unlink_large(large_of_body(body));
            let (layout, offset) = large_layout(size, align);
            system_dealloc(&self.metrics, body.sub(offset), layout);
        } else if let Some(offset) = self.resizable_tip(body, size) {
            self.chunks.last_mut().unwrap().top = offset;
        } else {
            write_hole(body.sub(WORD), block_bytes(size));
        }
    }

    /// Immediately free a buffer.
    ///
    /// SAFETY: there must be no other references to this buffer.
    pub(crate) unsafe fn free_buffer(&mut self, gc_box: GcBox) {
        debug_assert!(gc_box.is_buffer());
        let (size, align) = gc_box.body_layout();
        self.free_body(gc_box.body(), size, align);
        self.free_handle(gc_box);
    }

    /// Change the size in words of a buffer, keeping the first `used` bytes of its contents. Nothing
    /// is changed if this returns an error.
    ///
    /// SAFETY: there must be no live references into this buffer, and `used` bytes must fit both in
    /// the previous and in the new size.
    pub(crate) unsafe fn resize_buffer(
        &mut self,
        gc_box: GcBox,
        used: usize,
        new_words: usize,
        policy: Policy,
    ) -> Result<(), MemoryError> {
        let (old_size, align) = gc_box.body_layout();
        let old_body = gc_box.body();
        let new_size = new_words * WORD;
        debug_assert!(used <= old_size && used <= new_size);

        if is_large(old_size, align) && is_large(new_size, align) {
            // Let the allocator extend the allocation in place if it can.
            let (old_layout, offset) = large_layout(old_size, align);
            let (new_layout, _) = large_layout(new_size, align);
            let old_large = large_of_body(old_body);
            if policy == Policy::Try {
                // Most allocators will need both blocks at the same time.
                self.metrics.check_memory_limit(new_layout.size())?;
            }
            let ptr = realloc(old_body.sub(offset), old_layout, new_layout.size());
            if ptr.is_null() {
                match policy {
                    Policy::Try => return Err(self.metrics.out_of_memory()),
                    Policy::Must => handle_alloc_error(new_layout),
                }
            }
            self.metrics.mark_heap_grown(new_layout.size());
            self.metrics.mark_heap_shrunk(old_layout.size());
            let new_body = ptr.add(offset);
            let large = large_of_body(new_body);
            match (*large.as_ptr()).prev {
                Some(prev) => (*prev.as_ptr()).next = Some(large),
                None => self.large = Some(large),
            }
            if let Some(next) = (*large.as_ptr()).next {
                (*next.as_ptr()).prev = Some(large);
            }
            if let Some(sweep) = &mut self.sweep {
                if sweep.large == Some(old_large) {
                    sweep.large = Some(large);
                }
            }
            gc_box.set_body(new_body);
            gc_box.set_buffer_words(new_words);
            return Ok(());
        }

        if !is_large(old_size, align) && !is_large(new_size, align) {
            if let Some(offset) = self.resizable_tip(old_body, old_size) {
                if offset + block_bytes(new_size) <= CHUNK_BYTES {
                    self.chunks.last_mut().unwrap().top = offset + block_bytes(new_size);
                    gc_box.set_buffer_words(new_words);
                    return Ok(());
                }
            }
        }

        let new_body = self.allocate_body(gc_box, new_size, align, policy)?;
        ptr::copy_nonoverlapping(old_body, new_body, used);
        self.free_body(old_body, old_size, align);
        gc_box.set_body(new_body);
        gc_box.set_buffer_words(new_words);
        if self.sweep.is_some() {
            // The new block is not going to be visited by this sweep as an old one, so it has to look
            // the same as any other block which has been allocated during the sweep.
            gc_box.set_color(GcColor::White);
        }
        Ok(())
    }

    // Sweeping

    pub(crate) fn start_sweep(&mut self) {
        debug_assert!(self.sweep.is_none());
        self.sweep = Some(Sweep {
            src: START,
            dst: START,
            limit: match self.chunks.last() {
                Some(chunk) => Position {
                    chunk: self.chunks.len() - 1,
                    offset: chunk.top,
                },
                None => START,
            },
            small_done: false,
            large: self.large,
            dropped: self.dropped.take(),
        });
    }

    /// Process a single block.
    ///
    /// This removes white objects, resets the color of every other one, and compacts the heap.
    ///
    /// SAFETY: There must be no live references to the contents of any object.
    pub(crate) unsafe fn sweep_step(&mut self) -> SweepStep {
        let sweep = self.sweep.as_mut().expect("not sweeping");

        if !sweep.small_done {
            if sweep.src.chunk < self.chunks.len() {
                return self.sweep_small();
            }
            sweep.small_done = true;
            if self.chunks.last().is_some_and(|c| c.top == 0) {
                self.free_chunk(self.chunks.len() - 1);
            }
            return SweepStep::Continue;
        }

        if let Some(large) = sweep.large {
            sweep.large = (*large.as_ptr()).next;
            let gc_box = GcBox::from_handle(NonNull::new_unchecked((*large.as_ptr()).header));
            let (size, align) = gc_box.body_layout();
            return if let Some(vtable) = self.release_if_dead(gc_box) {
                self.unlink_large(large);
                let body = body_of_large(large);
                let (layout, offset) = large_layout(size, align);
                SweepStep::Freed(
                    box_size(size),
                    Dead {
                        body,
                        vtable,
                        large: Some((NonNull::new_unchecked(body.sub(offset)), layout)),
                    },
                )
            } else {
                SweepStep::Kept(box_size(size))
            };
        }

        if let Some(gc_box) = sweep.dropped {
            sweep.dropped = decode_link(gc_box.body());
            if gc_box.color() == GcColor::WhiteWeak {
                // A weak pointer to this object has been traced, it may still be used.
                gc_box.set_color(GcColor::White);
                self.add_dropped(gc_box);
            } else {
                self.free_handle(gc_box);
            }
            return SweepStep::Continue;
        }

        self.sweep = None;
        self.trim_handles();
        if let Some(spare) = self.spare.take() {
            if self.has_room(HEADROOM_BYTES) {
                system_dealloc(&self.metrics, spare.as_ptr(), CHUNK_LAYOUT);
            } else {
                self.spare = Some(spare);
            }
        }
        SweepStep::Done
    }

    unsafe fn sweep_small(&mut self) -> SweepStep {
        let sweep = self.sweep.as_mut().unwrap();
        let Position { chunk, offset } = sweep.src;

        if offset == self.chunks[chunk].top {
            if sweep.dst.chunk == chunk {
                // Some survivors are in this chunk, cut off the free space at the end.
                self.chunks[chunk].top = sweep.dst.offset;
                sweep.src = Position {
                    chunk: chunk + 1,
                    offset: 0,
                };
            } else {
                // Everything in this chunk was dead, or has been moved out of it.
                sweep.src.offset = 0;
                if sweep.limit.chunk == chunk {
                    sweep.limit.offset = 0;
                } else if sweep.limit.chunk > chunk {
                    sweep.limit.chunk -= 1;
                }
                self.free_chunk(chunk);
            }
            return SweepStep::Continue;
        }

        let src = self.chunks[chunk].at(offset);
        let gc_box = match read_block(src) {
            Block::Hole { bytes } => {
                sweep.src.offset += bytes;
                return SweepStep::Continue;
            }
            Block::Used(gc_box) => gc_box,
        };

        let (size, align) = gc_box.body_layout();
        let bytes = block_bytes(size);
        let is_new = sweep.src >= sweep.limit;
        sweep.src.offset += bytes;

        if !is_new {
            if let Some(vtable) = self.release_if_dead(gc_box) {
                write_hole(src, bytes);
                return SweepStep::Freed(
                    box_size(size),
                    Dead {
                        body: src.add(WORD),
                        vtable,
                        large: None,
                    },
                );
            }
        }

        self.slide(gc_box, src, bytes, align);
        SweepStep::Kept(box_size(size))
    }

    /// Move the block at `src` (which must be the one immediately preceding `sweep.src`) down to
    /// `sweep.dst`.
    unsafe fn slide(&mut self, gc_box: GcBox, src: *mut u8, bytes: usize, align: usize) {
        let sweep = self.sweep.as_mut().unwrap();

        if sweep.dst.chunk != sweep.src.chunk {
            // If the destination chunk has been the last one of the heap in the meantime, there may
            // be new blocks in it.
            sweep.dst.offset = self.chunks[sweep.dst.chunk].top;
        }

        let mut pad = padding(self.chunks[sweep.dst.chunk].at(sweep.dst.offset), align);
        if sweep.dst.chunk != sweep.src.chunk && sweep.dst.offset + pad + bytes > CHUNK_BYTES {
            // The destination chunk is full, continue at the start of the one that we are sweeping.
            sweep.dst = Position {
                chunk: sweep.src.chunk,
                offset: 0,
            };
            pad = padding(self.chunks[sweep.dst.chunk].at(0), align);
        }

        // `dst` never overtakes `src`. If they are in the same chunk then `src` is an aligned
        // position which is not before `dst`, so the first aligned position after `dst` can't be
        // after `src`. Otherwise, we just checked that the block fits.
        let dst_chunk = &mut self.chunks[sweep.dst.chunk];
        let pad_at = dst_chunk.at(sweep.dst.offset);
        let dst = dst_chunk.at(sweep.dst.offset + pad);
        if dst != src {
            ptr::copy(src as *const usize, dst as *mut usize, bytes / WORD);
            gc_box.set_body(dst.add(WORD));
        }
        if pad > 0 {
            write_hole(pad_at, pad);
        }
        sweep.dst.offset += pad + bytes;

        // Keep both chunks walkable.
        if sweep.dst.chunk == sweep.src.chunk {
            let gap = sweep.src.offset - sweep.dst.offset;
            if gap > 0 {
                write_hole(dst_chunk.at(sweep.dst.offset), gap);
            }
        } else {
            dst_chunk.top = sweep.dst.offset;
            write_hole(self.chunks[sweep.src.chunk].at(0), sweep.src.offset);
        }
    }

    /// Reset the color of a block. If it was dead, also release its handle and return the vtable
    /// required to drop its contents (if it has one).
    unsafe fn release_if_dead(&mut self, gc_box: GcBox) -> Option<Option<&'static CollectVtable>> {
        match gc_box.color() {
            GcColor::Black => {
                gc_box.set_color(GcColor::White);
                None
            }
            GcColor::White => {
                let vtable = (!gc_box.is_buffer()).then(|| gc_box.vtable());
                self.free_handle(gc_box);
                Some(vtable)
            }
            GcColor::WhiteWeak => {
                // There are no more strong pointers to this object, but there are weak ones. We can
                // release everything except the handle, which is required to know that the object
                // has been dropped.
                let vtable = gc_box.vtable();
                gc_box.set_color(GcColor::White);
                gc_box.set_dropped();
                self.add_dropped(gc_box);
                Some(Some(vtable))
            }
            GcColor::Gray => {
                debug_assert!(false, "unexpected gray object while sweeping");
                None
            }
        }
    }

    fn add_dropped(&mut self, gc_box: GcBox) {
        gc_box.set_body(encode_link(self.dropped));
        self.dropped = Some(gc_box);
    }

    fn free_chunk(&mut self, index: usize) {
        let chunk = self.chunks.remove(index);
        // SAFETY: allocated with this layout
        unsafe { system_dealloc(&self.metrics, chunk.base.as_ptr(), CHUNK_LAYOUT) };
    }

    /// Drop all of the objects in the heap, calling the given function with the size of each one.
    ///
    /// If this panics the remaining objects are leaked.
    ///
    /// SAFETY: No `Gc` pointer can be used after this.
    pub(crate) unsafe fn drop_all(mut self, mut freed: impl FnMut(usize)) {
        unsafe fn drop_body(gc_box: GcBox) {
            if !gc_box.is_buffer() {
                (gc_box.vtable().drop_value)(gc_box.body());
            }
        }

        for chunk in &self.chunks {
            let mut offset = 0;
            while offset < chunk.top {
                match read_block(chunk.at(offset)) {
                    Block::Hole { bytes } => offset += bytes,
                    Block::Used(gc_box) => {
                        let (size, _) = gc_box.body_layout();
                        offset += block_bytes(size);
                        freed(box_size(size));
                        drop_body(gc_box);
                    }
                }
            }
        }

        while let Some(large) = self.large {
            self.large = (*large.as_ptr()).next;
            let gc_box = GcBox::from_handle(NonNull::new_unchecked((*large.as_ptr()).header));
            let (size, align) = gc_box.body_layout();
            let (layout, offset) = large_layout(size, align);
            freed(box_size(size));
            drop_body(gc_box);
            system_dealloc(&self.metrics, gc_box.body().sub(offset), layout);
        }
    }
}

impl Drop for Heap {
    fn drop(&mut self) {
        while !self.chunks.is_empty() {
            self.free_chunk(self.chunks.len() - 1);
        }
        // SAFETY: nothing can use any of this anymore
        unsafe {
            if let Some(spare) = self.spare.take() {
                system_dealloc(&self.metrics, spare.as_ptr(), CHUNK_LAYOUT);
            }
            while let Some(segment) = self.segments.pop() {
                self.free_segment(segment);
            }
        }
    }
}

#[inline]
fn segment_handle(segment: NonNull<Segment>, index: usize) -> GcBox {
    assert!(index < SEGMENT_HANDLES);
    // SAFETY: the index is in bounds, and handles are only ever used through shared references.
    unsafe { GcBox::from_handle(segment.cast::<Handle>().add(index)) }
}

// Lists of handles are linked through their (otherwise unused) body pointer.

#[inline]
fn encode_link(link: Option<GcBox>) -> *mut u8 {
    match link {
        Some(gc_box) => gc_box.as_handle().as_ptr() as *mut u8,
        None => ptr::null_mut(),
    }
}

#[inline]
unsafe fn decode_link(link: *mut u8) -> Option<GcBox> {
    NonNull::new(link as *mut Handle).map(|h| GcBox::from_handle(h))
}
