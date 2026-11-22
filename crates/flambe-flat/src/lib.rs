//! Flat maps and sets: one sorted, contiguous `Vec`, searched by binary search.
//!
//! # When to use them
//!
//! Prefer these to `std`'s `HashMap`, `HashSet`, `BTreeMap` and `BTreeSet`. A
//! lookup in a flat map touches a few neighbouring cache lines, while a lookup
//! in a hash table or a B-tree follows a pointer to memory that is likely
//! somewhere else, and a `Vec` of pairs holds no buckets or nodes besides the
//! items themselves. Until a map holds many tens of thousands of items, the
//! contiguous one wins.
//!
//! What a flat map pays is an O(n) move on inserting into the middle. That
//! makes three cases cheap: a small map, a map built once (collecting sorts
//! once), and keys that arrive in order (each insert is an append). A large
//! map that is inserted into one item at a time in no particular order is the
//! case where a hash map has earned its place. Say so in a `NOTE:` where you
//! use one.
//!
//! When the keys are already dense small indices, like ids handed out by a
//! counter, a plain `Vec` indexed by the id beats both.
//!
//! The persistent `rpds` maps in a capture are a different matter. They are
//! there for structural sharing, so that cloning a capture costs only what
//! changed, and a flat map would make every clone a deep copy.
//!
//! # Built on `litemap`
//!
//! [`FlatMap`] and [`FlatSet`] wrap [`litemap::LiteMap`], from the ICU4X
//! project, and expose only the part of its API that Flambé uses, with `std`'s
//! semantics. Where litemap's differ, as its eager `Entry::or_default` does,
//! the wrapper follows `std`: see [`Entry::or_default`].

use std::borrow::Borrow;
use std::fmt;

#[cfg(feature = "serde")]
pub mod serde;

/// A map stored as one sorted `Vec` of key–value pairs.
///
/// Iteration is in key order. Collecting sorts once and keeps the last value
/// for a key that appears twice, as a `BTreeMap` does:
///
/// ```
/// use flambe_flat::FlatMap;
///
/// let map: FlatMap<u32, &str> = [(3, "c"), (1, "a"), (3, "C")].into_iter().collect();
/// assert_eq!(map.iter().collect::<Vec<_>>(), [(&1, &"a"), (&3, &"C")]);
/// ```
///
/// Fill one in place through [`FlatMap::entry`]:
///
/// ```
/// use flambe_flat::FlatMap;
///
/// let mut counts: FlatMap<char, u32> = FlatMap::new();
/// for c in "flambe".chars().chain("flat".chars()) {
///     *counts.entry(c).or_default() += 1;
/// }
/// assert_eq!(counts.get(&'f'), Some(&2));
/// assert_eq!(counts.get(&'z'), None);
/// ```
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct FlatMap<K, V>(litemap::LiteMap<K, V>);

impl<K, V> FlatMap<K, V> {
    /// An empty map.
    pub const fn new() -> Self {
        FlatMap(litemap::LiteMap::new_vec())
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The pairs, in key order, as one slice.
    pub fn as_slice(&self) -> &[(K, V)] {
        self.0.as_slice()
    }

    /// The pair with the smallest key.
    pub fn first(&self) -> Option<(&K, &V)> {
        self.0.first()
    }

    /// The pair with the largest key.
    pub fn last(&self) -> Option<(&K, &V)> {
        self.0.last()
    }

    /// The pairs, in key order.
    pub fn iter(&self) -> Iter<'_, K, V> {
        Iter(self.as_slice().iter())
    }

    /// The pairs, in key order, with each value mutable.
    pub fn iter_mut(&mut self) -> IterMut<'_, K, V> {
        IterMut(self.0.iter_mut())
    }

    /// The keys, in order.
    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &K> + ExactSizeIterator {
        self.iter().map(|(k, _)| k)
    }

    /// The values, in key order.
    pub fn values(&self) -> impl DoubleEndedIterator<Item = &V> + ExactSizeIterator {
        self.iter().map(|(_, v)| v)
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

impl<K: Ord, V> FlatMap<K, V> {
    /// An empty map with room for `capacity` pairs.
    pub fn with_capacity(capacity: usize) -> Self {
        FlatMap(litemap::LiteMap::with_capacity(capacity))
    }

    pub fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        self.0.get(key)
    }

    pub fn get_mut<Q>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        self.0.get_mut(key)
    }

    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        self.0.contains_key(key)
    }

    /// Set `key` to `value`, returning the value it replaced.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        self.0.insert(key, value)
    }

    /// Remove `key`, returning its value.
    pub fn remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        self.0.remove(key)
    }

    /// Keep only the pairs for which `keep` returns true.
    pub fn retain(&mut self, keep: impl FnMut(&K, &V) -> bool) {
        self.0.retain(keep);
    }

    /// The entry for `key`, to read or fill in place.
    pub fn entry(&mut self, key: K) -> Entry<'_, K, V> {
        Entry(self.0.entry(key))
    }
}

impl<K, V> Default for FlatMap<K, V> {
    fn default() -> Self {
        FlatMap::new()
    }
}

impl<K: fmt::Debug, V: fmt::Debug> fmt::Debug for FlatMap<K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl<K: Ord, V> FromIterator<(K, V)> for FlatMap<K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        FlatMap(iter.into_iter().collect())
    }
}

impl<K: Ord, V> Extend<(K, V)> for FlatMap<K, V> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, iter: I) {
        self.0.extend(iter);
    }
}

impl<K, V> IntoIterator for FlatMap<K, V> {
    type Item = (K, V);
    type IntoIter = std::vec::IntoIter<(K, V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_tuple_vec().into_iter()
    }
}

impl<'a, K, V> IntoIterator for &'a FlatMap<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, K, V> IntoIterator for &'a mut FlatMap<K, V> {
    type Item = (&'a K, &'a mut V);
    type IntoIter = IterMut<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

/// A [`FlatMap`]'s pairs, in key order: see [`FlatMap::iter`].
#[derive(Clone)]
pub struct Iter<'a, K, V>(std::slice::Iter<'a, (K, V)>);

impl<'a, K, V> Iterator for Iter<'a, K, V> {
    type Item = (&'a K, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(k, v)| (k, v))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl<K, V> DoubleEndedIterator for Iter<'_, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.0.next_back().map(|(k, v)| (k, v))
    }
}

impl<K, V> ExactSizeIterator for Iter<'_, K, V> {}

/// A [`FlatMap`]'s pairs, in key order, with each value mutable: see
/// [`FlatMap::iter_mut`].
pub struct IterMut<'a, K, V>(
    <Vec<(K, V)> as litemap::store::StoreIterableMut<'a, K, V>>::KeyValueIterMut,
);

impl<'a, K, V> Iterator for IterMut<'a, K, V> {
    type Item = (&'a K, &'a mut V);

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl<K, V> DoubleEndedIterator for IterMut<'_, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.0.next_back()
    }
}

/// One key's place in a [`FlatMap`], occupied or vacant: see
/// [`FlatMap::entry`].
pub struct Entry<'a, K, V>(litemap::Entry<'a, K, V, Vec<(K, V)>>);

impl<'a, K: Ord, V> Entry<'a, K, V> {
    /// The entry's value, inserting `value` first if it is vacant.
    pub fn or_insert(self, value: V) -> &'a mut V {
        self.0.or_insert(value)
    }

    /// The entry's value, inserting `make()` first only if it is vacant.
    pub fn or_insert_with(self, make: impl FnOnce() -> V) -> &'a mut V {
        self.0.or_insert_with(make)
    }

    /// The entry's value, inserting `V::default()` first only if it is vacant.
    ///
    /// Lazy, as `std`'s is. litemap's own `Entry::or_default` builds the
    /// default before it looks at the entry, so an occupied entry builds one
    /// and drops it. For a value whose default allocates, that is an
    /// allocation per call; on Flambé's event path it cost a fifth of ingest.
    ///
    /// ```
    /// use std::sync::atomic::{AtomicU32, Ordering};
    ///
    /// use flambe_flat::FlatMap;
    ///
    /// static DEFAULTS: AtomicU32 = AtomicU32::new(0);
    /// struct Counted;
    /// impl Default for Counted {
    ///     fn default() -> Counted {
    ///         DEFAULTS.fetch_add(1, Ordering::Relaxed);
    ///         Counted
    ///     }
    /// }
    ///
    /// let mut map: FlatMap<u32, Counted> = FlatMap::new();
    /// map.entry(1).or_default();
    /// map.entry(1).or_default();
    /// assert_eq!(DEFAULTS.load(Ordering::Relaxed), 1, "built once, for the vacant entry");
    /// ```
    pub fn or_default(self) -> &'a mut V
    where
        V: Default,
    {
        self.or_insert_with(V::default)
    }
}

/// A set stored as one sorted `Vec`.
///
/// ```
/// use flambe_flat::FlatSet;
///
/// let mut set = FlatSet::new();
/// assert!(set.insert(3), "3 is new");
/// assert!(set.insert(1), "1 is new");
/// assert!(!set.insert(3), "3 is already there");
/// assert!(set.contains(&1));
/// assert_eq!(set.iter().copied().collect::<Vec<_>>(), [1, 3]);
///
/// assert!(set.remove(&1));
/// assert!(!set.remove(&1));
/// assert_eq!(set.len(), 1);
/// ```
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct FlatSet<T>(litemap::LiteMap<T, ()>);

impl<T> FlatSet<T> {
    /// An empty set.
    pub const fn new() -> Self {
        FlatSet(litemap::LiteMap::new_vec())
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The items, in order.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &T> + ExactSizeIterator {
        self.0.as_slice().iter().map(|(item, ())| item)
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

impl<T: Ord> FlatSet<T> {
    /// An empty set with room for `capacity` items.
    pub fn with_capacity(capacity: usize) -> Self {
        FlatSet(litemap::LiteMap::with_capacity(capacity))
    }

    /// Add `item`, returning whether it was new.
    pub fn insert(&mut self, item: T) -> bool {
        self.0.try_insert(item, ()).is_none()
    }

    pub fn contains<Q>(&self, item: &Q) -> bool
    where
        T: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        self.0.contains_key(item)
    }

    /// Remove `item`, returning whether it was there.
    pub fn remove<Q>(&mut self, item: &Q) -> bool
    where
        T: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        self.0.remove(item).is_some()
    }
}

impl<T> Default for FlatSet<T> {
    fn default() -> Self {
        FlatSet::new()
    }
}

impl<T: fmt::Debug> fmt::Debug for FlatSet<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

/// Collecting sorts once and drops duplicates.
///
/// ```
/// use flambe_flat::FlatSet;
///
/// let set: FlatSet<u32> = [5, 2, 5, 9, 2].into_iter().collect();
/// assert_eq!(set.iter().copied().collect::<Vec<_>>(), [2, 5, 9]);
/// ```
impl<T: Ord> FromIterator<T> for FlatSet<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        FlatSet(iter.into_iter().map(|item| (item, ())).collect())
    }
}

impl<T: Ord> Extend<T> for FlatSet<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        self.0.extend(iter.into_iter().map(|item| (item, ())));
    }
}
