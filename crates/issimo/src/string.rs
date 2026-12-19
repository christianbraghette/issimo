use core::{
    fmt,
    hash::{Hash, Hasher},
    mem, ops, ptr, slice,
    str::{self, Utf8Error},
};

use issimo_gc::{
    lock::RefLock, metrics::MemoryError, Collect, Collection, DynSized, Finalization, Gc, GcVec,
    GcWeak, Mutation,
};

use crate::{
    string_utils::{debug_utf8_lossy, display_utf8_lossy},
    Integer,
};

/// The Lua string type.
///
/// Unlike Rust strings, Lua strings may contain *arbitrary bytes*, and as such are not necessarily
/// UTF-8.
#[derive(Copy, Clone, Collect)]
#[collect(no_drop)]
pub struct String<'gc>(Gc<'gc, StringInner>);

/// The header of a string.
///
/// This is immediately followed in memory either by the contents of the string, or (if `STATIC_BIT`
/// is set in the length) by a pointer to the contents. This allows strings which are part of the
/// program to stay in flash memory, for systems which have it directly mapped.
#[repr(C)]
pub struct StringInner {
    hash: u32,
    len: u32,
}

const STATIC_BIT: u32 = 1 << 31;

// SAFETY: The contents have the size given by the header (which is never modified), and they don't
// contain any pointers to the GC heap.
unsafe impl DynSized for StringInner {
    unsafe fn size(this: *const Self) -> usize {
        let len = (*this).len;
        mem::size_of::<StringInner>()
            + if len & STATIC_BIT != 0 {
                mem::size_of::<*const u8>()
            } else {
                len as usize
            }
    }

    fn needs_trace() -> bool {
        false
    }
}

impl StringInner {
    fn is_static(&self) -> bool {
        self.len & STATIC_BIT != 0
    }

    fn len(&self) -> usize {
        (self.len & !STATIC_BIT) as usize
    }

    fn checked_len(len: usize) -> Option<u32> {
        u32::try_from(len).ok().filter(|len| len & STATIC_BIT == 0)
    }
}

impl<'gc> String<'gc> {
    /// Create a string with the given length, by writing its contents directly into the GC heap.
    ///
    /// The provided buffer is initially filled with zeros.
    pub fn build(mc: &Mutation<'gc>, len: usize, write: impl FnOnce(&mut [u8])) -> String<'gc> {
        let checked_len = StringInner::checked_len(len).expect("string is too long");
        let size = mem::size_of::<StringInner>() + len;
        // SAFETY: `init` initializes both the header and all of the contents.
        String(unsafe { Gc::new_dyn(mc, size, |ptr| Self::init(ptr, checked_len, write)) })
    }

    /// Like [`String::build`], but returns an error if there is not enough memory.
    pub fn try_build(
        mc: &Mutation<'gc>,
        len: usize,
        write: impl FnOnce(&mut [u8]),
    ) -> Result<String<'gc>, MemoryError> {
        let checked_len =
            StringInner::checked_len(len).ok_or_else(|| mc.metrics().out_of_memory())?;
        let size = mem::size_of::<StringInner>() + len;
        // SAFETY: `init` initializes both the header and all of the contents.
        unsafe { Gc::try_new_dyn(mc, size, |ptr| Self::init(ptr, checked_len, write)).map(String) }
    }

    /// SAFETY: there must be space for `len` bytes after the header.
    unsafe fn init(header: *mut StringInner, len: u32, write: impl FnOnce(&mut [u8])) {
        let data = header.add(1) as *mut u8;
        data.write_bytes(0, len as usize);
        let data = slice::from_raw_parts_mut(data, len as usize);
        write(data);
        let hash = str_hash(data);
        header.write(StringInner { hash, len });
    }

    pub fn from_slice(mc: &Mutation<'gc>, s: impl AsRef<[u8]>) -> String<'gc> {
        let s = s.as_ref();
        Self::build(mc, s.len(), |buffer| buffer.copy_from_slice(s))
    }

    /// Create a string which points to the given static data instead of copying it.
    pub fn from_static<S: ?Sized + AsRef<[u8]>>(mc: &Mutation<'gc>, s: &'static S) -> String<'gc> {
        let s = s.as_ref();
        let pointer_size = mem::size_of::<*const u8>();
        if s.len() <= pointer_size {
            // It would not be smaller.
            return Self::from_slice(mc, s);
        }

        let size = mem::size_of::<StringInner>() + pointer_size;
        let len = StringInner::checked_len(s.len()).expect("string is too long") | STATIC_BIT;
        // SAFETY: we initialize both the header and the pointer.
        String(unsafe {
            Gc::new_dyn(mc, size, |header: *mut StringInner| {
                header.write(StringInner {
                    hash: str_hash(s),
                    len,
                });
                (header.add(1) as *mut *const u8).write_unaligned(s.as_ptr());
            })
        })
    }

    pub fn from_inner(inner: Gc<'gc, StringInner>) -> Self {
        Self(inner)
    }

    pub fn into_inner(self) -> Gc<'gc, StringInner> {
        self.0
    }

    pub fn stored_hash(self) -> u32 {
        self.0.hash
    }

    pub fn as_bytes(self) -> &'gc [u8] {
        // SAFETY: The contents are always initialized, and can't be moved or freed during 'gc.
        unsafe {
            let header = Gc::as_ptr(self.0);
            let data = header.add(1) as *const u8;
            let data = if (*header).is_static() {
                (data as *const *const u8).read_unaligned()
            } else {
                data
            };
            slice::from_raw_parts(data, (*header).len())
        }
    }
}

/// A 32-bit MurmurHash3.
pub(crate) fn str_hash(s: &[u8]) -> u32 {
    let mut h = 0x2f0b_4c47;
    let mut chunks = s.chunks_exact(4);
    for chunk in &mut chunks {
        let k = u32::from_le_bytes(chunk.try_into().unwrap());
        h ^= k
            .wrapping_mul(0xcc9e_2d51)
            .rotate_left(15)
            .wrapping_mul(0x1b87_3593);
        h = h.rotate_left(13).wrapping_mul(5).wrapping_add(0xe654_6b64);
    }
    let mut k = 0;
    for &b in chunks.remainder().iter().rev() {
        k = k << 8 | b as u32;
    }
    h ^= k
        .wrapping_mul(0xcc9e_2d51)
        .rotate_left(15)
        .wrapping_mul(0x1b87_3593);
    h ^= s.len() as u32;
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^ h >> 16
}

impl<'gc> fmt::Debug for String<'gc> {
    fn fmt(&self, fmt: &mut fmt::Formatter) -> fmt::Result {
        write!(fmt, "String({:?})", self.debug_lossy())
    }
}

impl<'gc> String<'gc> {
    pub fn len(self) -> Integer {
        // Can't be truncated, the length of a string is always less than 2^31.
        self.0.len() as Integer
    }

    pub fn to_str(self) -> Result<&'gc str, Utf8Error> {
        str::from_utf8(self.as_bytes())
    }

    /// Display a potentially non-utf8 `String` in a lossy way.
    pub fn display_lossy(self) -> impl fmt::Display + 'gc {
        display_utf8_lossy(self.as_bytes())
    }

    /// Debug a potentially non-utf8 `String` in a lossy way.
    pub fn debug_lossy(self) -> impl fmt::Debug + 'gc {
        debug_utf8_lossy(self.as_bytes())
    }

    /// Equivalent to `self == other`, but faster as it can use the stored hashes.
    #[inline]
    pub fn fast_eq(self, other: String<'gc>) -> bool {
        Gc::ptr_eq(self.0, other.0)
            || (self.stored_hash() == other.stored_hash() && self.as_bytes() == other.as_bytes())
    }
}

impl<'gc> ops::Deref for String<'gc> {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl<'gc> AsRef<[u8]> for String<'gc> {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl<'gc, T> PartialEq<T> for String<'gc>
where
    T: ?Sized + AsRef<[u8]>,
{
    fn eq(&self, other: &T) -> bool {
        self.as_bytes() == other.as_ref()
    }
}

impl<'gc> Eq for String<'gc> {}

impl<'gc> Hash for String<'gc> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u32(self.stored_hash())
    }
}

/// Mix the address of some object into a 32-bit hash.
pub(crate) fn ptr_hash<T>(ptr: *const T) -> u32 {
    let addr = ptr.addr() as u64;
    // The lowest bits are always zero for anything with an alignment.
    let addr = (addr >> 3) as u32 ^ (addr >> 32) as u32 ^ (addr as u32) << 29;
    addr.wrapping_mul(0x9e37_79b1)
}

/// Returns the sequence of slots to probe in an open addressing table. The number of slots must be a
/// power of two.
fn probe(hash: u32, slots: usize) -> impl Iterator<Item = usize> {
    debug_assert!(slots.is_power_of_two());
    let start = hash as usize;
    (0..slots).map(move |i| start.wrapping_add(i) & (slots - 1))
}

/// Returns the number of slots to use for a table which must hold `len` elements, so that it is
/// neither more than 3/4 full, nor has to be grown again immediately.
fn slots_for(len: usize) -> usize {
    (len + len / 3 + 1).next_power_of_two().max(8)
}

/// All of the interned strings, in an open addressing table with linear probing.
#[derive(Default)]
struct DynStrings<'gc> {
    slots: GcVec<'gc, Option<GcWeak<'gc, StringInner>>>,
    len: usize,
}

// SAFETY: The weak pointers are not traced, so that there is no need to look at all strings again each time
// that a new one is added. This is only allowed if all dead strings are removed before the next sweep, which
// `InternedStringSet::finalize` does. Therefore sets can't be created outside of this crate.
unsafe impl<'gc> Collect for DynStrings<'gc> {
    #[inline]
    fn trace(&self, cc: &Collection) {
        self.slots.trace_buffer(cc);
    }
}

impl<'gc> DynStrings<'gc> {
    fn find(&self, mc: &Mutation<'gc>, hash: u32, s: &[u8]) -> Option<String<'gc>> {
        for i in probe(hash, self.slots.len().max(1)) {
            let weak = (*self.slots.get(i)?)?;
            // Dead strings are normally removed by `remove_dead` before they are dropped.
            if let Some(string) = weak.upgrade(mc).map(String::from_inner) {
                if string.stored_hash() == hash && string == s {
                    return Some(string);
                }
            }
        }
        None
    }

    /// Insert a string, which must not be already present.
    fn insert(&mut self, mc: &Mutation<'gc>, string: String<'gc>) {
        if (self.len + 1) * 4 > self.slots.len() * 3 {
            let is_full = self.len + 1 >= self.slots.len();
            if self.rehash(mc).is_err() && is_full {
                // Strings don't have to be interned, this only means that equal ones aren't shared.
                return;
            }
        }
        self.insert_unchecked(string);
        self.len += 1;
    }

    /// Change the number of slots to what is appropriate for the current number of strings.
    fn rehash(&mut self, mc: &Mutation<'gc>) -> Result<(), MemoryError> {
        let live = self.slots.iter().filter_map(|s| (*s)?.upgrade(mc));
        let len = live.count();
        let mut slots = GcVec::new();
        slots.try_resize(mc, slots_for(len + 1), None)?;
        self.len = len;
        let old_slots = mem::replace(&mut self.slots, slots);
        let live = || old_slots.iter().filter_map(|s| (*s)?.upgrade(mc));
        for inner in live() {
            self.insert_unchecked(String(inner));
        }
        old_slots.free(mc);
        Ok(())
    }

    fn insert_unchecked(&mut self, string: String<'gc>) {
        let slot = probe(string.stored_hash(), self.slots.len())
            .find(|&i| self.slots[i].is_none())
            .expect("no free slots");
        self.slots[slot] = Some(Gc::downgrade(string.0));
    }

    /// Remove all strings that are about to be collected.
    fn remove_dead(&mut self, fc: &Finalization<'gc>) {
        let mut i = 0;
        while i < self.slots.len() {
            match self.slots[i] {
                Some(weak) if weak.is_dead(fc) => {
                    self.remove_slot(fc, i);
                    // Another string may have been moved to this slot, so look at it again.
                }
                _ => i += 1,
            }
        }
        if slots_for(self.len) * 4 <= self.slots.len() {
            // This only releases unused memory, so it does not matter if it fails.
            let _ = self.rehash(fc);
        }
    }

    /// Remove the string in this slot, and move other strings as required to not leave a hole that
    /// would make them unreachable.
    fn remove_slot(&mut self, mc: &Mutation<'gc>, mut hole: usize) {
        let mask = self.slots.len() - 1;
        self.len -= 1;
        let mut i = hole;
        loop {
            i = (i + 1) & mask;
            let Some(weak) = self.slots[i].filter(|_| i != hole) else {
                break;
            };
            // The contents of a string that has been dropped are not available anymore, but this can't
            // happen because strings are always removed first.
            let Some(inner) = weak.upgrade(mc) else {
                continue;
            };
            // This can be moved to the hole only if the hole is not before its initial slot.
            let initial = inner.hash as usize & mask;
            if (i.wrapping_sub(initial) & mask) >= (i.wrapping_sub(hole) & mask) {
                self.slots[hole] = self.slots[i];
                hole = i;
            }
        }
        self.slots[hole] = None;
    }
}

#[derive(Copy, Clone, Collect)]
#[collect(no_drop)]
struct StaticEntry<'gc> {
    #[collect(require_static)]
    data: *const u8,
    string: String<'gc>,
}

/// A map from the address of static strings to their corresponding Lua string.
///
/// This is only an optimization to avoid having to hash the same strings over and over.
#[derive(Default, Collect)]
#[collect(no_drop)]
struct StaticStrings<'gc> {
    slots: GcVec<'gc, Option<StaticEntry<'gc>>>,
    len: usize,
}

impl<'gc> StaticStrings<'gc> {
    fn find(&self, s: &'static [u8]) -> Option<String<'gc>> {
        for i in probe(ptr_hash(s.as_ptr()) >> 8, self.slots.len().max(1)) {
            let entry = (*self.slots.get(i)?)?;
            if ptr::eq(entry.data, s.as_ptr()) && entry.string.0.len() == s.len() {
                return Some(entry.string);
            }
        }
        None
    }

    /// Insert an entry, which must not be already present.
    fn insert(&mut self, mc: &Mutation<'gc>, entry: StaticEntry<'gc>) {
        if (self.len + 1) * 4 > self.slots.len() * 3 {
            let mut slots = GcVec::new();
            if slots.try_resize(mc, slots_for(self.len + 1), None).is_ok() {
                let old_slots = mem::replace(&mut self.slots, slots);
                for &entry in old_slots.iter().flatten() {
                    self.insert_unchecked(entry);
                }
                old_slots.free(mc);
            } else if self.len + 1 >= self.slots.len() {
                return;
            }
        }
        self.insert_unchecked(entry);
        self.len += 1;
    }

    fn insert_unchecked(&mut self, entry: StaticEntry<'gc>) {
        let slot = probe(ptr_hash(entry.data) >> 8, self.slots.len())
            .find(|&i| self.slots[i].is_none())
            .expect("no free slots");
        self.slots[slot] = Some(entry);
    }
}

/// A set of shared, immutable `String` values that are de-duplicated to save space.
///
/// If the given string is the same as a previously interned string, and that interned string is
/// still "live", then a pointer to the previous string is returned instead of a newly allocated
/// string.
///
/// If there is no matching existing live interned string, then a new string is allocated.
///
/// Strings longer than [`InternedStringSet::MAX_LEN`] are never de-duplicated. They are unlikely to
/// be used more than once, so it would only be a waste of time and memory.
#[derive(Copy, Clone, Collect)]
#[collect(no_drop)]
pub struct InternedStringSet<'gc> {
    dyn_strings: Gc<'gc, RefLock<DynStrings<'gc>>>,
    static_strings: Gc<'gc, RefLock<StaticStrings<'gc>>>,
}

impl<'gc> InternedStringSet<'gc> {
    /// The maximum length of strings that are interned.
    pub const MAX_LEN: usize = 40;

    /// [`InternedStringSet::finalize`] must be called before every sweep.
    pub(crate) fn new(mc: &Mutation<'gc>) -> InternedStringSet<'gc> {
        InternedStringSet {
            dyn_strings: Gc::new(mc, RefLock::default()),
            static_strings: Gc::new(mc, RefLock::default()),
        }
    }

    fn intern_with(
        self,
        mc: &Mutation<'gc>,
        s: &[u8],
        create: impl FnOnce() -> String<'gc>,
    ) -> String<'gc> {
        if s.len() > Self::MAX_LEN {
            return create();
        }
        let found = self.dyn_strings.borrow().find(mc, str_hash(s), s);
        found.unwrap_or_else(|| {
            let string = create();
            self.dyn_strings.borrow_mut(mc).insert(mc, string);
            string
        })
    }

    pub fn intern(self, mc: &Mutation<'gc>, s: &[u8]) -> String<'gc> {
        self.intern_with(mc, s, || String::from_slice(mc, s))
    }

    pub fn intern_static(self, mc: &Mutation<'gc>, s: &'static [u8]) -> String<'gc> {
        let found = self.static_strings.borrow().find(s);
        found.unwrap_or_else(|| {
            let string = self.intern_with(mc, s, || String::from_static(mc, s));
            self.static_strings.borrow_mut(mc).insert(
                mc,
                StaticEntry {
                    data: s.as_ptr(),
                    string,
                },
            );
            string
        })
    }

    /// Like [`InternedStringSet::intern_static`], but the result can be garbage collected.
    pub(crate) fn intern_flash(self, mc: &Mutation<'gc>, s: &'static [u8]) -> String<'gc> {
        self.intern_with(mc, s, || String::from_static(mc, s))
    }

    /// Create a string with the given length by writing its contents, which are initially zero.
    ///
    /// This does not require any temporary memory.
    pub fn build(
        self,
        mc: &Mutation<'gc>,
        len: usize,
        write: impl FnOnce(&mut [u8]),
    ) -> String<'gc> {
        if len > Self::MAX_LEN {
            String::build(mc, len, write)
        } else {
            let mut buffer = [0; Self::MAX_LEN];
            let buffer = &mut buffer[..len];
            write(buffer);
            self.intern(mc, buffer)
        }
    }

    /// Like [`InternedStringSet::build`], but returns an error if there is not enough memory.
    pub fn try_build(
        self,
        mc: &Mutation<'gc>,
        len: usize,
        write: impl FnOnce(&mut [u8]),
    ) -> Result<String<'gc>, MemoryError> {
        if len > Self::MAX_LEN {
            String::try_build(mc, len, write)
        } else {
            mc.ensure_headroom()?;
            Ok(self.build(mc, len, write))
        }
    }

    /// Must be called when the arena is fully marked, immediately before sweeping it.
    pub(crate) fn finalize(self, fc: &Finalization<'gc>) {
        self.dyn_strings.borrow_mut(fc).remove_dead(fc);
    }
}

#[cfg(test)]
mod tests {
    use issimo_gc::{arena::rootless_mutate, Arena, Rootable};

    use super::*;

    #[test]
    fn test_string_header() {
        rootless_mutate(|mc| {
            let test1 = String::build(mc, 6, |b| b.copy_from_slice(b"test 1"));
            let test3 = String::from_slice(mc, b"test 3");
            let test4 = String::from_slice(mc, b"test 4444 4444 4444 4444");
            let test5 = String::from_static(mc, b"test 55555 55555 55555 55555 55555");
            let test6 = String::from_static(mc, b"test 666666");
            let empty = String::from_static(mc, b"");
            let long = String::from_slice(mc, [7; 10_000]);

            assert_eq!(test1.as_bytes(), b"test 1");
            assert_eq!(test3.as_bytes(), b"test 3");
            assert_eq!(test4.as_bytes(), b"test 4444 4444 4444 4444");
            assert_eq!(test5.as_bytes(), b"test 55555 55555 55555 55555 55555");
            assert_eq!(test6.as_bytes(), b"test 666666");
            assert_eq!(empty.as_bytes(), b"");
            assert_eq!(long.as_bytes(), [7; 10_000]);

            let same = String::from_slice(mc, b"test 55555 55555 55555 55555 55555");
            assert!(same.fast_eq(test5));
            assert!(!same.fast_eq(test4));
        });
    }

    #[test]
    fn interning_survives_collection() {
        type Root<'gc> = (
            InternedStringSet<'gc>,
            Gc<'gc, RefLock<std::vec::Vec<String<'gc>>>>,
        );

        let mut arena = Arena::<Rootable![Root<'_>]>::new(|mc| {
            (InternedStringSet::new(mc), Gc::new(mc, RefLock::default()))
        });

        for round in 0..20u32 {
            arena.mutate(|mc, (set, strings)| {
                let mut strings = strings.borrow_mut(mc);
                for i in 0..200u32 {
                    let s = std::format!("string {}", round * 100 + i);
                    let a = set.intern(mc, s.as_bytes());
                    let b = set.intern(mc, s.as_bytes());
                    assert_eq!(a, s.as_bytes());
                    assert!(Gc::ptr_eq(a.0, b.0));
                    if i % 7 == 0 {
                        strings.push(a);
                    }
                }
                // Everything that is still alive must be found.
                for &s in strings.iter() {
                    assert!(Gc::ptr_eq(set.intern(mc, &s).0, s.0));
                }
                if round % 5 == 4 {
                    strings.clear();
                }
            });
            arena
                .mark_all()
                .unwrap()
                .finalize(|fc, (set, _)| set.finalize(fc));
            arena.collect_all();
            arena.mutate(|_, (set, strings)| {
                let set = set.dyn_strings.borrow();
                let used = set.slots.iter().flatten().count();
                assert_eq!(set.len, used);
                let mut live: std::vec::Vec<_> =
                    strings.borrow().iter().map(|s| Gc::id(s.0)).collect();
                live.sort();
                live.dedup();
                assert_eq!(used, live.len());
            });
        }
    }
}
