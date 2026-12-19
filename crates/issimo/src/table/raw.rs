use core::{fmt, mem};

use issimo_gc::{metrics::MemoryError, Collect, Collection, Finalization, Gc, GcVec, Mutation};
use thiserror::Error;

use super::{
    array::ValueArray,
    packed::{self, Payload, Tag},
};
use crate::{
    num::number_to_integer, string::ptr_hash, Callback, Closure, Function, Integer, Number, String,
    Table, Thread, UserData, Value,
};

#[derive(Debug, Copy, Clone, Error)]
pub enum InvalidTableKey {
    #[error("table index is NaN")]
    IsNaN,
    #[error("table index is nil")]
    IsNil,
}

/// An error from setting a value in a table, in which case the table has not been modified.
#[derive(Debug, Copy, Clone, Error)]
pub enum TableError {
    #[error("{0}")]
    InvalidKey(#[from] InvalidTableKey),
    #[error("not enough memory")]
    OutOfMemory(#[from] MemoryError),
}

/// Whether an operation has to succeed even if it exceeds the memory limit.
#[derive(Copy, Clone, Eq, PartialEq)]
enum Limit {
    Enforce,
    Ignore,
}

fn resize_vec<'gc, T: Copy>(
    mc: &Mutation<'gc>,
    vec: &mut GcVec<'gc, T>,
    len: usize,
    value: T,
    limit: Limit,
) -> Result<(), MemoryError> {
    match limit {
        Limit::Enforce => vec.try_resize(mc, len, value),
        Limit::Ignore => {
            vec.resize(mc, len, value);
            Ok(())
        }
    }
}

#[derive(Debug, Copy, Clone, Collect)]
#[collect(no_drop)]
pub enum NextValue<'gc> {
    /// The key provided to [`Table::next`] was found and there is an element present after it.
    ///
    /// As a special case, this may be returned if the key provided to [`Table::next`] was an
    /// integer that is a valid index into the array part of the table, *whether or not* that key
    /// is actually present. This matches the behavior of PUC-Rio Lua and is necessary to allow any
    /// field to be set to `Nil` during iteration.
    Found { key: Value<'gc>, value: Value<'gc> },
    /// The key provided to [`Table::next`] was found and it was the last entry in iteration order.
    Last,
    /// The key provided to [`Table::next`] did not match an existing entry.
    NotFound,
}

/// Arrays with at least this length do not double their size when they grow.
const MIN_SLOW_GROWTH: usize = 32;

/// The storage of a [`Table`], which has an array part and a map part.
///
/// The map part uses the same algorithm as PUC-Rio Lua, a chained scatter table with Brent's
/// variation: all nodes are stored in a single array, colliding nodes are linked in a list, and a
/// node which is not in its main position always collides with one which is. This performs well even
/// when the map is completely full, so there is no need for any free space.
///
/// Unlike in PUC-Rio Lua the number of nodes does not have to be a power of two.
pub struct RawTable<'gc> {
    array: ValueArray<'gc>,
    nodes: GcVec<'gc, Node<'gc>>,
    /// All nodes at or after this index have been used at least once since the last rehash.
    last_free: usize,
    weak: WeakMode,
    // These belong to `Table`, but do not need any additional memory here.
    /// Whether this is in the list of weak tables, it is never removed from it.
    pub(crate) is_weak_registered: bool,
    /// Whether the `__gc` metamethod has to be called for this table.
    pub(crate) is_finalizer_registered: bool,
}

/// Which references of a table do not keep their objects alive.
#[derive(Debug, Copy, Clone, Default, Eq, PartialEq)]
pub(crate) struct WeakMode {
    /// A value is only kept alive as long as its key is also reachable in some other way.
    pub keys: bool,
    pub values: bool,
}

// SAFETY: Everything is traced, except for some entries of weak tables. A table can only become weak by
// calling `set_weak_mode`, which requires that it is registered in `Finalizers`. Entries that have not been
// traced are then either removed or resurrected before any object is freed.
unsafe impl<'gc> Collect for RawTable<'gc> {
    #[inline]
    fn trace(&self, cc: &Collection) {
        if self.weak == WeakMode::default() {
            self.array.trace(cc);
            self.nodes.trace(cc);
        } else {
            self.trace_weak(cc);
        }
    }
}

/// An entry of the map part. Keys and values are packed, so that this has 16 bytes on a 32-bit system.
#[derive(Copy, Clone)]
struct Node<'gc> {
    key: KeyPayload<'gc>,
    value: Payload<'gc>,
    /// The index of the next node in this chain plus one, or zero if this is the last one.
    next: u32,
    key_tag: KeyTag,
    value_tag: Tag,
}

#[derive(Copy, Clone)]
#[repr(C)]
union KeyPayload<'gc> {
    live: Payload<'gc>,
    dead: *const (),
}

#[derive(Copy, Clone, Eq, PartialEq)]
enum KeyTag {
    Empty,
    Dead,
    Live(Tag),
}

// SAFETY: this traces the key and the value, except for dead keys which are not used as a pointer.
unsafe impl<'gc> Collect for Node<'gc> {
    #[inline]
    fn trace(&self, cc: &Collection) {
        // SAFETY: the payloads always match the tags.
        unsafe {
            if let KeyTag::Live(tag) = self.key_tag {
                packed::trace(tag, self.key.live, cc);
            }
            packed::trace(self.value_tag, self.value, cc);
        }
    }
}

impl<'gc> Node<'gc> {
    const EMPTY: Self = Node {
        key: KeyPayload { live: Payload::NIL },
        value: Payload::NIL,
        next: 0,
        key_tag: KeyTag::Empty,
        value_tag: Tag::Nil,
    };

    fn new(key: CanonicalKey<'gc>, value: Value<'gc>, next: u32) -> Self {
        let mut node = Self {
            next,
            ..Self::EMPTY
        };
        node.set_key(Key::Live(key));
        node.set_value(value);
        node
    }

    /// Nodes with a non-nil value always have a live key.
    #[inline]
    fn key(&self) -> Key<'gc> {
        // SAFETY: the payload always matches the tag.
        unsafe {
            match self.key_tag {
                KeyTag::Empty => Key::Empty,
                KeyTag::Dead => Key::Dead(self.key.dead),
                KeyTag::Live(tag) => Key::Live(match packed::unpack(tag, self.key.live) {
                    Value::Nil => unreachable!(),
                    Value::Boolean(b) => CanonicalKey::Boolean(b),
                    Value::Integer(i) => CanonicalKey::Integer(i),
                    Value::Number(n) => CanonicalKey::Number(n.to_bits()),
                    Value::String(s) => CanonicalKey::String(s),
                    Value::Table(t) => CanonicalKey::Table(t),
                    Value::Function(Function::Closure(c)) => CanonicalKey::Closure(c),
                    Value::Function(Function::Callback(c)) => CanonicalKey::Callback(c),
                    Value::Thread(t) => CanonicalKey::Thread(t),
                    Value::UserData(u) => CanonicalKey::UserData(u),
                }),
            }
        }
    }

    #[inline]
    fn set_key(&mut self, key: Key<'gc>) {
        (self.key_tag, self.key) = match key {
            Key::Empty => (KeyTag::Empty, KeyPayload { live: Payload::NIL }),
            Key::Dead(dead) => (KeyTag::Dead, KeyPayload { dead }),
            Key::Live(key) => {
                let (tag, live) = packed::pack(key.to_value());
                (KeyTag::Live(tag), KeyPayload { live })
            }
        };
    }

    /// Compares the key without converting it first.
    #[inline(always)]
    fn has_live_key(&self, key: CanonicalKey<'gc>) -> bool {
        // SAFETY: the payload always matches the tag.
        unsafe {
            match key {
                CanonicalKey::String(s) => {
                    self.key_tag == KeyTag::Live(Tag::String) && self.key.live.string.fast_eq(s)
                }
                CanonicalKey::Integer(i) => {
                    self.key_tag == KeyTag::Live(Tag::Integer) && self.key.live.integer == i
                }
                key => matches!(self.key(), Key::Live(live) if live == key),
            }
        }
    }

    #[cold]
    fn has_dead_key(&self, key: CanonicalKey<'gc>) -> bool {
        matches!(self.key(), Key::Dead(id) if key.id() == Some(id))
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.key_tag == KeyTag::Empty
    }

    #[inline]
    fn value(&self) -> Value<'gc> {
        // SAFETY: the payload always matches the tag.
        unsafe { packed::unpack(self.value_tag, self.value) }
    }

    #[inline]
    fn set_value(&mut self, value: Value<'gc>) {
        (self.value_tag, self.value) = packed::pack(value);
    }

    #[inline]
    fn has_value(&self) -> bool {
        self.value_tag != Tag::Nil
    }

    /// Returns the contents of this node if it is in use.
    fn entry(&self) -> Option<(CanonicalKey<'gc>, Value<'gc>)> {
        if !self.has_value() {
            return None;
        }
        match self.key() {
            Key::Live(key) => Some((key, self.value())),
            _ => None,
        }
    }
}

impl<'gc> fmt::Debug for RawTable<'gc> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let array = self
            .array
            .iter()
            .enumerate()
            .map(|(i, v)| (array_index_to_key(i), v));
        let map = self
            .nodes
            .iter()
            .filter_map(|n| n.entry())
            .map(|(k, v)| (k.to_value(), v));
        f.debug_map()
            .entries(
                array
                    .chain(map)
                    .map(|(k, v)| (k.debug_shallow(), v.debug_shallow())),
            )
            .finish()
    }
}

impl<'gc> RawTable<'gc> {
    /// Create an empty table, this does not allocate.
    pub fn new() -> Self {
        Self {
            array: ValueArray::new(),
            nodes: GcVec::new(),
            last_free: 0,
            weak: WeakMode::default(),
            is_weak_registered: false,
            is_finalizer_registered: false,
        }
    }

    /// # Safety
    ///
    /// Tables with any weak references must be registered in [`Finalizers`](crate::finalizers::Finalizers).
    pub(crate) unsafe fn set_weak_mode(&mut self, weak: WeakMode) {
        self.weak = weak;
    }

    #[cold]
    fn trace_weak(&self, cc: &Collection) {
        self.array.trace_buffer(cc);
        self.nodes.trace_buffer(cc);

        // Strings are values and not objects, so they are never removed.
        let trace_value = |value: &Value<'gc>| {
            if !self.weak.values || matches!(value, Value::String(_)) {
                value.trace(cc);
            }
        };
        for value in self.array.iter() {
            trace_value(&value);
        }
        for node in self.nodes.iter() {
            // Other keys are not used anymore, and do not contain any pointer.
            if let Some((key, value)) = node.entry() {
                let is_weak_key = self.weak.keys && key.is_object();
                if !is_weak_key {
                    key.to_value().trace(cc);
                    trace_value(&value);
                }
                // Otherwise `mark_ephemerons` does this if the key is alive.
                else if matches!(value, Value::String(_)) {
                    value.trace(cc);
                }
            }
        }
    }

    /// Keep all values alive if their weak keys are alive. Returns true if there were any, so there may be
    /// more of them after marking everything that they refer to.
    pub(crate) fn mark_ephemerons(&self, fc: &Finalization<'gc>) -> bool {
        let mut resurrected = false;
        if self.weak.keys && !self.weak.values {
            for (key, value) in self.nodes.iter().filter_map(|n| n.entry()) {
                if !key.to_value().is_dead(fc) {
                    resurrected |= value.resurrect(fc);
                }
            }
        }
        resurrected
    }

    /// Returns true if this weak table has any entry with a dead value, or with a dead key if `keys` is set.
    pub(crate) fn has_dead(&self, fc: &Finalization<'gc>, keys: bool) -> bool {
        self.array.iter().any(|v| v.is_dead(fc))
            || self
                .nodes
                .iter()
                .filter_map(|n| n.entry())
                .any(|(k, v)| is_dead_entry(fc, k, v, keys))
    }

    /// Remove all entries with dead objects, as in `has_dead`.
    pub(crate) fn remove_dead(&mut self, fc: &Finalization<'gc>, keys: bool) {
        for i in 0..self.array.len() {
            if self.array.get(i).is_some_and(|value| value.is_dead(fc)) {
                self.array.set(i, Value::Nil);
            }
        }
        for node in self.nodes.iter_mut() {
            if let Some((key, value)) = node.entry() {
                if is_dead_entry(fc, key, value, keys) {
                    node.set_value(Value::Nil);
                    node.set_key(key.kill());
                }
            }
        }
    }

    pub fn with_capacity(
        mc: &Mutation<'gc>,
        array_capacity: usize,
        map_capacity: usize,
    ) -> Result<Self, MemoryError> {
        let mut this = Self::new();
        this.array.grow(mc, array_capacity, false)?;
        this.resize_map(mc, map_capacity, Limit::Enforce)?;
        Ok(this)
    }

    #[inline]
    pub fn get(&self, key: Value<'gc>) -> Value<'gc> {
        if let Value::String(s) = key {
            return self.get_key(CanonicalKey::String(s));
        }

        if let Some(index) = to_array_index(key) {
            if let Some(v) = self.array.get(index) {
                return v;
            }
        }

        match CanonicalKey::new(key) {
            Ok(key) => self.get_key(key),
            Err(_) => Value::Nil,
        }
    }

    /// The same as `get` with a string, which is the most common case for constant keys.
    #[inline(never)]
    pub(crate) fn get_field(&self, key: String<'gc>) -> Value<'gc> {
        match self.find_field(key) {
            Some(node) => node.value(),
            None => Value::Nil,
        }
    }

    /// The same as `replace` with a string.
    #[inline(never)]
    pub(crate) fn replace_field(&mut self, key: String<'gc>, value: Value<'gc>) -> bool {
        // The key must be changed when an entry is removed, which is done by `set`.
        if value.is_nil() {
            return false;
        }
        let Some(index) = self.find_field_index(key) else {
            return false;
        };
        let node = &mut self.nodes[index];
        let is_present = node.has_value();
        if is_present {
            node.set_value(value);
        }
        is_present
    }

    #[inline]
    fn find_field(&self, key: String<'gc>) -> Option<&Node<'gc>> {
        self.find_field_index(key).map(|i| &self.nodes[i])
    }

    /// Find the node for a string, but only if it is not dead.
    #[inline(always)]
    fn find_field_index(&self, key: String<'gc>) -> Option<usize> {
        let nodes = &self.nodes[..];
        let mut i = ((key.stored_hash() as u64 * nodes.len() as u64) >> 32) as usize;
        // This also fails if there are no nodes at all.
        let mut node = nodes.get(i)?;
        loop {
            if node.key_tag == KeyTag::Live(Tag::String) {
                // SAFETY: the payload always matches the tag.
                let other = unsafe { node.key.live.string };
                if other.fast_eq(key) {
                    return Some(i);
                }
            }
            i = node.next.checked_sub(1)? as usize;
            node = &nodes[i];
        }
    }

    /// Change the value of an entry which already exists. Does nothing if there is none, and returns false.
    #[inline]
    pub(crate) fn replace(&mut self, key: Value<'gc>, value: Value<'gc>) -> bool {
        if let Some(replaced) =
            to_array_index(key).and_then(|i| self.array.replace_present(i, value))
        {
            return replaced;
        }
        // The key must be changed when an entry is removed, which is done by `set`.
        if value.is_nil() {
            return false;
        }
        let Ok(key) = CanonicalKey::new(key) else {
            return false;
        };
        match self.find(key) {
            Some(i) if self.nodes[i].has_value() => {
                self.nodes[i].set_value(value);
                true
            }
            _ => false,
        }
    }

    /// Get a value from the map part of the table.
    #[inline]
    fn get_key(&self, key: CanonicalKey<'gc>) -> Value<'gc> {
        match self.find(key) {
            Some(i) => self.nodes[i].value(),
            None => Value::Nil,
        }
    }

    pub fn set(
        &mut self,
        mc: &Mutation<'gc>,
        key: Value<'gc>,
        value: Value<'gc>,
    ) -> Result<Value<'gc>, TableError> {
        self.set_with(mc, key, value, Limit::Enforce)
    }

    /// Like [`RawTable::set`], but allowed to exceed the memory limit.
    pub fn set_unlimited(
        &mut self,
        mc: &Mutation<'gc>,
        key: Value<'gc>,
        value: Value<'gc>,
    ) -> Result<Value<'gc>, InvalidTableKey> {
        self.set_with(mc, key, value, Limit::Ignore)
            .map_err(|e| match e {
                TableError::InvalidKey(e) => e,
                TableError::OutOfMemory(_) => unreachable!(),
            })
    }

    fn set_with(
        &mut self,
        mc: &Mutation<'gc>,
        key: Value<'gc>,
        value: Value<'gc>,
        limit: Limit,
    ) -> Result<Value<'gc>, TableError> {
        // If the key is an array candidate and less than the current length of the array, it will
        // go there.
        let index_key = to_array_index(key);
        if let Some(index) = index_key {
            if let Some(old) = self.array.get(index) {
                self.array.set(index, value);
                return Ok(old);
            }
        }

        let key = CanonicalKey::new(key)?;

        if let Some(i) = self.find(key) {
            let node = &mut self.nodes[i];
            // If the value is nil then we are removing this entry, otherwise the key may have to be
            // resurrected if it is dead.
            node.set_key(if value.is_nil() {
                key.kill()
            } else {
                Key::Live(key)
            });
            let old = node.value();
            node.set_value(value);
            return Ok(old);
        }

        if value.is_nil() || self.insert_no_grow(key, value) {
            return Ok(Value::Nil);
        }

        // If a new element does not fit in either the array or map part of the table, we need to
        // grow.

        if let Some(index_key) = index_key {
            // We have an array-candidate key, so we'd like to grow the array and place it there,
            // if possible.
            let optimal_size = self.optimal_array_size(index_key);
            if optimal_size > index_key {
                self.resize_array(mc, optimal_size, limit)?;
                // If the value is non-nil, it should have been replaced in the map part without
                // needing to grow.
                debug_assert!(!self.array.is_present(index_key));
                self.array.set(index_key, value);
                return Ok(Value::Nil);
            }
        }

        // If we can't grow the array, we need to grow the map and place the key there. This always
        // leaves enough space to make the cost of rehashing amortized over the next insertions.
        let len = self.map_len();
        self.resize_map(mc, len + (len / 2).max(1), limit)?;
        let inserted = self.insert_no_grow(key, value);
        assert!(inserted);
        Ok(Value::Nil)
    }

    /// Compute the optimal size for the array part after adding a new key, by finding the largest
    /// array size such that at least half of the elements in the array would be in use.
    ///
    /// This is a power of two, except for larger arrays: they only grow by half of their size if that is enough
    /// for all of the elements. The old and the new array are in memory at the same time while growing.
    fn optimal_array_size(&self, new_index: usize) -> usize {
        // First, we find the total count of array candidate elements across the array part, the
        // map part, and the newly inserted key.

        const USIZE_BITS: usize = usize::BITS as usize;

        // Count of array-candidate elements based on the highest bit in the index
        let mut array_counts = [0usize; USIZE_BITS];
        // Total count of all array-candidate elements
        let mut array_total = 0;
        // Highest index for every bit
        let mut last_index = [0usize; USIZE_BITS];

        let mut count = |i: usize| {
            let bit = highest_bit(i);
            array_counts[bit] += 1;
            last_index[bit] = last_index[bit].max(i);
            array_total += 1;
        };

        for (i, e) in self.array.iter().enumerate() {
            if !e.is_nil() {
                count(i);
            }
        }
        for (key, _) in self.nodes.iter().filter_map(|n| n.entry()) {
            if let Some(i) = key.to_array_index() {
                count(i);
            }
        }
        count(new_index);

        let mut optimal_size = 0;
        let mut total = 0;
        let mut required_size = 0;
        for i in 0..USIZE_BITS {
            if (1usize << i) / 2 >= array_total {
                break;
            }

            if array_counts[i] > 0 {
                total += array_counts[i];
                if total > (1 << i) / 2 {
                    optimal_size = 1 << i;
                    required_size = last_index[i] + 1;
                }
            }
        }

        let len = self.array.len();
        if len >= MIN_SLOW_GROWTH {
            optimal_size = optimal_size.min(required_size.max(len + len / 2));
        }
        optimal_size
    }

    /// Returns a 'border' for this table.
    ///
    /// See [`Table::length`] for a more full description of what this means.
    pub fn length(&self) -> Integer {
        // Binary search for a border. Entry at max must be Nil, min must be 0 or entry at min must
        // be != Nil.
        fn binary_search<F: Fn(Integer) -> bool>(
            mut min: Integer,
            mut max: Integer,
            is_nil: F,
        ) -> Integer {
            while max - min > 1 {
                let mid = min + (max - min) / 2;
                if is_nil(mid) {
                    max = mid;
                } else {
                    min = mid;
                }
            }
            min
        }

        let array_len: Integer = self.array.len().try_into().unwrap();
        let is_nil_in_map = |i| self.get_key(CanonicalKey::Integer(i)).is_nil();

        if array_len > 0 && !self.array.is_present(self.array.len() - 1) {
            // If the array part ends in a Nil, there must be a border inside it
            binary_search(0, array_len, |i| !self.array.is_present(i as usize - 1))
        } else if self.nodes.is_empty() || array_len == Integer::MAX {
            // If the array part does not end in a nil but the map part is empty, then the array
            // length is a border.
            array_len
        } else {
            // Otherwise, we check the map part for a border. We need to find some nil value in the
            // map part as the max for a binary search.
            let min = array_len;
            let mut max = array_len + 1;
            while !is_nil_in_map(max) {
                if max == Integer::MAX {
                    // If we can't find a nil entry by doubling, then the table is pathological. We
                    // return the favor with a pathological answer: Integer::MAX + 1 can't exist in
                    // the table, therefore it is Nil, so since the table contains Integer::MAX,
                    // Integer::MAX is a border.
                    return Integer::MAX;
                }
                max = max.saturating_mul(2);
            }

            // We have found a max where table[max] == nil, so we can now binary search
            binary_search(min, max, is_nil_in_map)
        }
    }

    /// Returns the next key for this table in iteration order following the given `key`.
    ///
    /// See [`Table::next`] for a more full description of what this means.
    pub fn next(&self, key: Value<'gc>) -> NextValue<'gc> {
        // The array part is always first in our iteration order, followed by the nodes of the map
        // part.
        let array_start = if key.is_nil() {
            Some(0)
        } else {
            // In order to satisfy our rule that setting an entry to `Nil` is always allowed during
            // iteration, we must allow being provided a missing entry in the array portion.
            to_array_index(key)
                .filter(|&i| i < self.array.len())
                .map(|i| i + 1)
        };

        let map_start = if let Some(start) = array_start {
            for i in start..self.array.len() {
                if let Some(value) = self.array.get(i).filter(|v| !v.is_nil()) {
                    return NextValue::Found {
                        key: array_index_to_key(i),
                        value,
                    };
                }
            }
            0
        } else {
            // This also finds entries which have been set to `Nil`.
            match CanonicalKey::new(key).ok().and_then(|k| self.find(k)) {
                Some(i) => i + 1,
                None => return NextValue::NotFound,
            }
        };

        match self.nodes[map_start..].iter().find_map(|n| n.entry()) {
            Some((key, value)) => NextValue::Found {
                key: key.to_value(),
                value,
            },
            None => NextValue::Last,
        }
    }

    /// The length of the array part of the table.
    ///
    /// All integer keys that *can* fit into the array part of the table will always be stored there. This means
    /// that every integer key `1 <= key <= array_len()` is in the array, even if its value is `Value::Nil`.
    ///
    /// The length of the array part of the table and the length of the table itself are
    /// independent. There may be integral keys *outside* of the array part of the table, even for
    /// sequences.
    ///
    /// If you need to treat the table as purely array-like, and need to ensure that the entire
    /// sequence fits in the array part of the table, you can grow the array part of the table to be
    /// equal to its current length. Remember that non-sequence tables can be pathological, and can
    /// have arbitrarily large borders (numbers returned by `RawTable::length()`).
    pub fn array_len(&self) -> usize {
        self.array.len()
    }

    /// Insert a value into the array part of the table, and shift all elements from `index` to `end` to the right.
    /// The one at `end` is removed. Both start at zero, so `index` belongs to the key `index + 1`.
    ///
    /// # Panics
    ///
    /// Panics if `index > end` or if `end` is not in the array part.
    pub fn array_insert(&mut self, index: usize, end: usize, value: Value<'gc>) {
        self.array.rotate_right(index..end + 1);
        self.array.set(index, value);
    }

    /// Remove a value from the array part of the table, and shift all elements after it up to `end` to the left.
    /// The one at `end` is then `Value::Nil`. Both start at zero, so `index` belongs to the key `index + 1`.
    ///
    /// # Panics
    ///
    /// Panics if `index > end` or if `end` is not in the array part.
    pub fn array_remove(&mut self, index: usize, end: usize) -> Value<'gc> {
        self.array.rotate_left(index..end + 1);
        let value = self.array.get(end).unwrap_or_default();
        self.array.set(end, Value::Nil);
        value
    }

    /// Grow the array part of the table to accommodate for at *least* `additional` more elements.
    ///
    /// The array part may have trailing nil values at the end.
    ///
    /// The map part of the table is forbidden from having keys that could be in the array part, so
    /// this may move elements from the map part of the table into the array part.
    pub fn grow_array(&mut self, mc: &Mutation<'gc>, additional: usize) -> Result<(), MemoryError> {
        if additional > 0 {
            let len = self.array.len();
            let new_len = len.saturating_add(additional);
            self.resize_array(mc, new_len.max(len + len / 2).max(4), Limit::Enforce)?;
        }
        Ok(())
    }

    fn resize_array(
        &mut self,
        mc: &Mutation<'gc>,
        new_len: usize,
        limit: Limit,
    ) -> Result<(), MemoryError> {
        debug_assert!(new_len >= self.array.len());
        self.array.grow(mc, new_len, limit == Limit::Ignore)?;

        // We need to take any newly valid array keys from the map part.
        let mut moved = false;
        for node in self.nodes.iter_mut() {
            if let Some(i) = node.entry().and_then(|(key, _)| key.to_array_index()) {
                if i < self.array.len() {
                    // The key is an integer, so it does not have to be killed.
                    self.array.set(i, node.value());
                    node.set_value(Value::Nil);
                    moved = true;
                }
            }
        }
        if moved {
            // This only releases unused memory, so it does not matter if it fails.
            let _ = self.resize_map(mc, self.map_len(), limit);
        }
        Ok(())
    }

    /// Reserve space in the map part of the table for at least `additional` more elements.
    pub fn reserve_map(
        &mut self,
        mc: &Mutation<'gc>,
        additional: usize,
    ) -> Result<(), MemoryError> {
        let free = self.nodes[..self.last_free]
            .iter()
            .filter(|n| n.is_empty())
            .count();
        if additional > free {
            let len = self.map_len().saturating_add(additional);
            self.resize_map(mc, len, Limit::Enforce)?;
        }
        Ok(())
    }

    /// Count the used entries in the map part.
    fn map_len(&self) -> usize {
        self.nodes.iter().filter(|n| n.has_value()).count()
    }

    /// Change the number of nodes in the map part, which must be enough for all of the entries. This
    /// also removes all of the dead keys. Nothing is changed if this returns an error.
    fn resize_map(
        &mut self,
        mc: &Mutation<'gc>,
        size: usize,
        limit: Limit,
    ) -> Result<(), MemoryError> {
        if !u32::try_from(size).is_ok_and(|s| s < u32::MAX) {
            return Err(mc.metrics().out_of_memory());
        }
        let mut nodes = GcVec::new();
        resize_vec(mc, &mut nodes, size, Node::EMPTY, limit)?;
        let old_nodes = mem::replace(&mut self.nodes, nodes);
        self.last_free = size;
        for (key, value) in old_nodes.iter().filter_map(|n| n.entry()) {
            let inserted = self.insert_no_grow(key, value);
            assert!(inserted);
        }
        old_nodes.free(mc);
        Ok(())
    }

    /// The index of the first node to check when looking for a key. There must be at least one node.
    #[inline]
    fn main_position(&self, key: CanonicalKey<'gc>) -> usize {
        // This maps the hash to the range without requiring a division or a power of two.
        ((key.hash() as u64 * self.nodes.len() as u64) >> 32) as usize
    }

    /// Find the node for a key, even if it is dead.
    #[inline]
    fn find(&self, key: CanonicalKey<'gc>) -> Option<usize> {
        if self.nodes.is_empty() {
            return None;
        }
        let mut i = self.main_position(key);
        let mut dead = None;
        loop {
            let node = &self.nodes[i];
            match node.key_tag {
                KeyTag::Live(_) if node.has_live_key(key) => return Some(i),
                // A new string can have the same identity as a dead key, while there is also an entry for
                // another string with the same contents. So this is only the result if there is no live key.
                KeyTag::Dead if dead.is_none() && node.has_dead_key(key) => dead = Some(i),
                _ => {}
            }
            match node.next.checked_sub(1) {
                Some(next) => i = next as usize,
                None => return dead,
            }
        }
    }

    /// Insert a key which is not in the map, returns false if there is no space for it.
    fn insert_no_grow(&mut self, key: CanonicalKey<'gc>, value: Value<'gc>) -> bool {
        debug_assert!(!value.is_nil());
        if self.nodes.is_empty() {
            return false;
        }

        let main = self.main_position(key);
        let Some((other_key, _)) = self.nodes[main].entry() else {
            // The main position is free. If it has been used before it can still be in the middle of
            // some chain, so `next` must not be changed.
            let node = &mut self.nodes[main];
            node.set_key(Key::Live(key));
            node.set_value(value);
            return true;
        };

        // Find a node which is not part of any chain.
        let free = loop {
            let Some(i) = self.last_free.checked_sub(1) else {
                return false;
            };
            self.last_free = i;
            if self.nodes[i].is_empty() {
                break i;
            }
        };

        let other_main = self.main_position(other_key);
        if other_main == main {
            // The other node is in its main position, so the new one goes into the free node.
            self.nodes[free] = Node::new(key, value, self.nodes[main].next);
            self.nodes[main].next = free as u32 + 1;
        } else {
            // The other node is not in its main position, so move it to the free node to make space
            // for the new one.
            let mut previous = other_main;
            loop {
                let next = self.nodes[previous].next as usize - 1;
                if next == main {
                    break;
                }
                previous = next;
            }
            self.nodes[previous].next = free as u32 + 1;
            self.nodes[free] = self.nodes[main];
            self.nodes[main] = Node::new(key, value, 0);
        }
        true
    }
}

fn is_dead_entry<'gc>(
    fc: &Finalization<'gc>,
    key: CanonicalKey<'gc>,
    value: Value<'gc>,
    keys: bool,
) -> bool {
    value.is_dead(fc) || (keys && key.to_value().is_dead(fc))
}

#[derive(Debug, Copy, Clone)]
enum CanonicalKey<'gc> {
    Boolean(bool),
    Integer(Integer),
    Number(u32),
    String(String<'gc>),
    Table(Table<'gc>),
    Closure(Closure<'gc>),
    Callback(Callback<'gc>),
    Thread(Thread<'gc>),
    UserData(UserData<'gc>),
}

impl<'gc> CanonicalKey<'gc> {
    fn new(value: Value<'gc>) -> Result<Self, InvalidTableKey> {
        Ok(match value {
            Value::Nil => {
                return Err(InvalidTableKey::IsNil);
            }
            Value::Number(n) => {
                // NaN keys are disallowed, float keys which are exactly equal to some integer are
                // considered integer keys.
                if n.is_nan() {
                    return Err(InvalidTableKey::IsNaN);
                } else if let Some(i) = number_to_integer(n) {
                    CanonicalKey::Integer(i)
                } else {
                    // Zeros are integers, so all of the remaining numbers are only equal if they
                    // have the same bits.
                    CanonicalKey::Number(n.to_bits())
                }
            }
            Value::Boolean(b) => CanonicalKey::Boolean(b),
            Value::Integer(i) => CanonicalKey::Integer(i),
            Value::String(s) => CanonicalKey::String(s),
            Value::Table(t) => CanonicalKey::Table(t),
            Value::Function(Function::Closure(c)) => CanonicalKey::Closure(c),
            Value::Function(Function::Callback(c)) => CanonicalKey::Callback(c),
            Value::Thread(t) => CanonicalKey::Thread(t),
            Value::UserData(u) => CanonicalKey::UserData(u),
        })
    }

    fn to_value(self) -> Value<'gc> {
        match self {
            CanonicalKey::Boolean(b) => b.into(),
            CanonicalKey::Integer(i) => i.into(),
            CanonicalKey::Number(n) => Number::from_bits(n).into(),
            CanonicalKey::String(s) => s.into(),
            CanonicalKey::Table(t) => t.into(),
            CanonicalKey::Closure(c) => c.into(),
            CanonicalKey::Callback(c) => c.into(),
            CanonicalKey::Thread(t) => t.into(),
            CanonicalKey::UserData(u) => u.into(),
        }
    }

    fn to_array_index(self) -> Option<usize> {
        match self {
            CanonicalKey::Integer(i) => to_array_index(Value::Integer(i)),
            _ => None,
        }
    }

    /// Whether this can be a weak key, strings are values and not objects.
    fn is_object(self) -> bool {
        self.id().is_some() && !matches!(self, CanonicalKey::String(_))
    }

    /// The identity of keys which are pointers to a GC object.
    fn id(self) -> Option<*const ()> {
        Some(match self {
            CanonicalKey::Boolean(_) | CanonicalKey::Integer(_) | CanonicalKey::Number(_) => {
                return None
            }
            CanonicalKey::String(s) => Gc::id(s.into_inner()),
            CanonicalKey::Table(t) => Gc::id(t.into_inner()),
            CanonicalKey::Closure(c) => Gc::id(c.into_inner()),
            CanonicalKey::Callback(c) => Gc::id(c.into_inner()),
            CanonicalKey::Thread(t) => Gc::id(t.into_inner()),
            CanonicalKey::UserData(u) => Gc::id(u.into_inner()),
        })
    }

    /// Only the highest bits are used for small tables, so they must be well distributed.
    #[inline]
    fn hash(self) -> u32 {
        match self {
            CanonicalKey::String(s) => s.stored_hash(),
            CanonicalKey::Integer(i) => (i as u32).wrapping_mul(0x9e37_79b1),
            CanonicalKey::Number(n) => (n ^ n >> 15).wrapping_mul(0x9e37_79b1),
            CanonicalKey::Boolean(b) => (b as u32) << 31,
            key => key.id().map_or(0, ptr_hash),
        }
    }

    /// Returns the key to use for an entry which has been removed.
    fn kill(self) -> Key<'gc> {
        match self.id() {
            Some(id) => Key::Dead(id),
            None => Key::Live(self),
        }
    }
}

impl<'gc> PartialEq for CanonicalKey<'gc> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        match (*self, *other) {
            (CanonicalKey::String(a), CanonicalKey::String(b)) => a.fast_eq(b),
            (CanonicalKey::Integer(a), CanonicalKey::Integer(b)) => a == b,
            (CanonicalKey::Number(a), CanonicalKey::Number(b)) => a == b,
            (CanonicalKey::Boolean(a), CanonicalKey::Boolean(b)) => a == b,
            (CanonicalKey::Table(a), CanonicalKey::Table(b)) => a == b,
            (CanonicalKey::Closure(a), CanonicalKey::Closure(b)) => a == b,
            (CanonicalKey::Callback(a), CanonicalKey::Callback(b)) => a == b,
            (CanonicalKey::Thread(a), CanonicalKey::Thread(b)) => a == b,
            (CanonicalKey::UserData(a), CanonicalKey::UserData(b)) => a == b,
            _ => false,
        }
    }
}

// A table key which may be "live" or "dead".
//
// "Removed" keys in tables do not actually have their entry removed, instead the value is set to
// Nil and the key is set to a dead key if it is a GC object.
//
// This is done to make iteration predictable in the presence of any table mutation that does not
// cause the table to grow.
#[derive(Debug, Copy, Clone)]
enum Key<'gc> {
    /// This node has never been used.
    Empty,
    Live(CanonicalKey<'gc>),
    /// The object with this identity may have already been collected, and the same identity may even
    /// belong to a new object. This is fine, as a dead key has no value: it can only be matched when
    /// iterating (during which the key is still alive), or when inserting the new object (which can
    /// take over this node, because it is already in the correct chain).
    Dead(*const ()),
}

// If the given key can live in the array part of the table (integral value greater than zero),
// returns the associated array index.
#[inline]
fn to_array_index<'gc>(key: Value<'gc>) -> Option<usize> {
    let i = match key {
        Value::Integer(i) => i,
        Value::Number(f) => number_to_integer(f)?,
        _ => return None,
    };

    if i > 0 {
        usize::try_from(i - 1).ok()
    } else {
        None
    }
}

fn array_index_to_key<'gc>(i: usize) -> Value<'gc> {
    Value::Integer((i + 1).try_into().unwrap())
}

// Returns the place of the highest set bit in the given i, i = 0 returns 0, i = 1 returns 1, i = 2
// returns 2, i = 3 returns 2, and so on.
fn highest_bit(i: usize) -> usize {
    i.checked_ilog2().map(|i| i + 1).unwrap_or(0) as usize
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, mem, vec::Vec};

    use crate::{num::Rng, Lua, Table, Value};

    use super::*;

    #[test]
    fn node_size() {
        if mem::size_of::<usize>() == 4 {
            assert_eq!(mem::size_of::<Value>(), 8);
            assert_eq!(mem::size_of::<Node>(), 16);
        }
    }

    /// Compare the table with a `HashMap` after a random sequence of operations.
    #[test]
    fn random_operations() {
        for seed in 0..20 {
            let mut rng = Rng::from_seed(seed, 0);
            // Use both dense and sparse integer keys.
            let key_range = [10, 100, 1000, 1_000_000][seed as usize % 4];
            let mut lua = Lua::empty();
            let table = lua.enter(|ctx| ctx.stash(Table::new(&ctx)));
            let mut model = HashMap::new();

            for round in 0..40 {
                lua.enter(|ctx| {
                    let table = ctx.fetch(&table);
                    for _ in 0..50 {
                        let k = rng.next_in_range(-3, key_range);
                        let v = rng.next_in_range(1, 1_000_000);
                        // Odd keys are strings, which are allocated every time.
                        let key = if k % 2 == 0 {
                            Value::Integer(k)
                        } else {
                            String::from_slice(&ctx, std::format!("{k}")).into()
                        };
                        let remove = rng.next_in_range(0, 9) < if round > 25 { 8 } else { 3 };
                        let (old, value) = if remove {
                            (model.remove(&k), Value::Nil)
                        } else {
                            (model.insert(k, v), Value::Integer(v))
                        };
                        let replaced = table.set_raw(&ctx, key, value).unwrap();
                        assert_eq!(replaced.to_integer(), old);
                        assert_eq!(table.get_raw(key).to_integer(), model.get(&k).copied());
                        if let Value::String(field) = key {
                            let mut state = table.into_inner().borrow_mut(&ctx);
                            let raw_table = &mut state.raw_table;
                            let value = raw_table.get_field(field);
                            assert_eq!(value.to_integer(), model.get(&k).copied());
                            // Never adds or removes an entry
                            assert!(!raw_table.replace_field(field, Value::Nil));
                            let new_value = v.wrapping_add(1);
                            let replaced = raw_table.replace_field(field, new_value.into());
                            assert_eq!(replaced, !value.is_nil());
                            if replaced {
                                assert_eq!(raw_table.get(key).to_integer(), Some(new_value));
                                model.insert(k, new_value);
                            }
                        }
                    }

                    let mut entries: Vec<(Integer, Integer)> = table
                        .iter()
                        .map(|(k, v)| (k.to_integer().unwrap(), v.to_integer().unwrap()))
                        .collect();
                    entries.sort();
                    let mut expected: Vec<_> = model.iter().map(|(k, v)| (*k, *v)).collect();
                    expected.sort();
                    assert_eq!(entries, expected);

                    let length = table.length();
                    let has = |i: Integer| !table.get_raw(Value::Integer(i)).is_nil();
                    assert!((length == 0 || has(length)) && !has(length + 1));
                });
                if round % 4 == 0 {
                    lua.gc_collect();
                }
            }
        }
    }

    /// Every type of value, while the array grows, is shifted, and its objects are moved by the collector.
    #[test]
    fn array_values() {
        fn check(index: usize, value: Value) {
            match (index % 7, value) {
                (0, Value::Nil) => {}
                (1, Value::Boolean(b)) => assert_eq!(b, index % 2 == 0),
                (2, Value::Integer(i)) => assert_eq!(i, index as i32),
                (3, Value::Number(n)) => assert_eq!(n, index as f32 + 0.5),
                (4, Value::String(s)) => {
                    assert_eq!(s.as_bytes(), std::format!("value {index}").as_bytes())
                }
                (5, Value::Table(t)) => {
                    assert_eq!(t.get_raw(1.into()).to_integer(), Some(index as i32))
                }
                (6, Value::Function(Function::Callback(_))) => {}
                (_, value) => panic!("{index}: {value:?}"),
            }
        }

        let mut lua = Lua::empty();
        let table = lua.enter(|ctx| ctx.stash(Table::new(&ctx)));
        let mut expected = Vec::new();
        for round in 0..60usize {
            lua.enter(|ctx| {
                let mut state = ctx.fetch(&table).into_inner().borrow_mut(&ctx);
                let table = &mut state.raw_table;
                if table.array_len() < expected.len() + 10 {
                    table.grow_array(&ctx, 10).unwrap();
                }
                for index in round * 10..round * 10 + 10 {
                    let value = match index % 7 {
                        0 => Value::Nil,
                        1 => Value::Boolean(index % 2 == 0),
                        2 => Value::Integer(index as i32),
                        3 => Value::Number(index as f32 + 0.5),
                        4 => String::from_slice(&ctx, std::format!("value {index}")).into(),
                        5 => {
                            let t = Table::new(&ctx);
                            t.set_raw(&ctx, 1.into(), (index as i32).into()).unwrap();
                            t.into()
                        }
                        _ => Callback::from_fn(&ctx, |_, _, _| Ok(crate::CallbackReturn::Return))
                            .into(),
                    };
                    let position = index * 31 % (expected.len() + 1);
                    table.array_insert(position, expected.len(), value);
                    expected.insert(position, index);
                }
                for i in 0..3 {
                    let position = (round * 17 + i) % expected.len();
                    let value = table.array_remove(position, expected.len() - 1);
                    check(expected.remove(position), value);
                }
            });
            lua.gc_collect();
            lua.enter(|ctx| {
                let table = ctx.fetch(&table);
                for (i, &index) in expected.iter().enumerate() {
                    check(index, table.get_raw((i as i32 + 1).into()));
                }
                assert!(table.get_raw((expected.len() as i32 + 1).into()).is_nil());
            });
            assert_eq!(expected.len(), (round + 1) * 7);
        }
    }

    #[test]
    fn array_growth() {
        let mut lua = Lua::empty();
        lua.enter(|ctx| {
            let mut table = RawTable::new();
            let mut resized = 0;
            for i in 1..=5000 {
                let old_len = table.array.len();
                table.set(&ctx, i.into(), i.into()).unwrap();
                let len = table.array.len();
                assert!(len >= i as usize && table.nodes.is_empty());
                if old_len != len {
                    resized += 1;
                    assert!(old_len < MIN_SLOW_GROWTH || len <= old_len + old_len / 2);
                }
            }
            assert!(resized <= 25, "{resized}");

            // No element may get lost if they are added in a different order.
            let mut table = RawTable::new();
            for i in (1..=5000).rev() {
                table.set(&ctx, i.into(), i.into()).unwrap();
            }
            assert!((1..=5000).all(|i| table.get(i.into()).to_integer() == Some(i)));
        });
    }

    /// Long strings are not interned, so there can be different ones with the same contents.
    #[test]
    fn dead_key_with_reused_identity() {
        let mut lua = Lua::empty();
        let table = lua.enter(|ctx| ctx.stash(Table::new(&ctx)));
        for round in 0..200 {
            lua.enter(|ctx| {
                let table = ctx.fetch(&table);
                let key = |i: i32| String::from_slice(&ctx, std::format!("key {i}")).into();
                for i in 0..12 {
                    table.set_raw(&ctx, key(i), Value::Integer(i)).unwrap();
                }
                for i in 0..12 {
                    if (i + round) % 3 == 0 {
                        table.set_raw(&ctx, key(i), Value::Nil).unwrap();
                    }
                }
            });
            lua.gc_collect();
            lua.enter(|ctx| {
                let table = ctx.fetch(&table);
                // All of these reuse the memory of the dead keys.
                for _ in 0..4 {
                    for i in 0..12 {
                        let key = String::from_slice(&ctx, std::format!("key {i}")).into();
                        let expected = if (i + round) % 3 == 0 { None } else { Some(i) };
                        assert_eq!(table.get_raw(key).to_integer(), expected);
                    }
                }
                assert_eq!(
                    table.iter().count(),
                    (0..12).filter(|i| (i + round) % 3 != 0).count()
                );
            });
        }
    }

    #[test]
    fn remove_while_iterating() {
        let mut lua = Lua::empty();
        lua.enter(|ctx| {
            let table = Table::new(&ctx);
            for i in 0..100 {
                let key = String::from_slice(&ctx, std::format!("key {i}"));
                table.set_raw(&ctx, key.into(), Value::Integer(i)).unwrap();
                table.set_raw(&ctx, Value::Integer(i), key.into()).unwrap();
            }
            let mut count = 0;
            for (k, _) in table.iter() {
                table.set_raw(&ctx, k, Value::Nil).unwrap();
                count += 1;
            }
            assert_eq!(count, 200);
            assert!(table.iter().next().is_none());
        });
    }
}
