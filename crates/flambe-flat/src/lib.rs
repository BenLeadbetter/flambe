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
//! [`FlatMap`] is [`litemap::LiteMap`], from the ICU4X project, with its
//! whole API. [`FlatSet`] is a set built on top of it.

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
/// Make an empty one with [`Default`] (litemap names its constructor
/// `new_vec`). Fill one in place with [`FlatEntry::or_insert_default`], not
/// litemap's `or_default`: see [`FlatEntry`].
///
/// ```
/// use flambe_flat::{FlatEntry, FlatMap};
///
/// let mut counts: FlatMap<char, u32> = FlatMap::default();
/// for c in "flambe".chars().chain("flat".chars()) {
///     *counts.entry(c).or_insert_default() += 1;
/// }
/// assert_eq!(counts.get(&'f'), Some(&2));
/// assert_eq!(counts.get(&'z'), None);
/// ```
pub type FlatMap<K, V> = litemap::LiteMap<K, V>;

/// A lazy `or_default` for a [`FlatMap`]'s entries.
///
/// litemap's own `Entry::or_default` builds `V::default()` before it looks at
/// the entry, so an occupied entry builds a default and drops it. For a value
/// whose default allocates, that is an allocation per call; on Flambé's event
/// path it cost a fifth of ingest. The workspace's `clippy.toml` disallows it.
///
/// ```
/// use std::sync::atomic::{AtomicU32, Ordering};
///
/// use flambe_flat::{FlatEntry, FlatMap};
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
/// let mut map: FlatMap<u32, Counted> = FlatMap::default();
/// map.entry(1).or_insert_default();
/// map.entry(1).or_insert_default();
/// assert_eq!(DEFAULTS.load(Ordering::Relaxed), 1, "built once, for the vacant entry");
/// ```
pub trait FlatEntry<'a, V> {
    /// The entry's value, inserting `V::default()` first only if it is vacant.
    fn or_insert_default(self) -> &'a mut V;
}

impl<'a, K: Ord, V: Default> FlatEntry<'a, V> for litemap::Entry<'a, K, V, Vec<(K, V)>> {
    fn or_insert_default(self) -> &'a mut V {
        match self {
            litemap::Entry::Occupied(entry) => entry.into_mut(),
            litemap::Entry::Vacant(entry) => entry.insert(V::default()),
        }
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
#[derive(Clone, PartialEq, Eq)]
pub struct FlatSet<T> {
    items: FlatMap<T, ()>,
}

impl<T> FlatSet<T> {
    /// An empty set.
    pub const fn new() -> Self {
        FlatSet {
            items: FlatMap::new_vec(),
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The items, in order.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &T> {
        self.items.keys()
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }
}

impl<T: Ord> FlatSet<T> {
    /// An empty set with room for `capacity` items.
    pub fn with_capacity(capacity: usize) -> Self {
        FlatSet {
            items: FlatMap::with_capacity(capacity),
        }
    }

    /// Add `item`, returning whether it was new.
    pub fn insert(&mut self, item: T) -> bool {
        self.items.try_insert(item, ()).is_none()
    }

    pub fn contains(&self, item: &T) -> bool {
        self.items.contains_key(item)
    }

    /// Remove `item`, returning whether it was there.
    pub fn remove(&mut self, item: &T) -> bool {
        self.items.remove(item).is_some()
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
        FlatSet {
            items: iter.into_iter().map(|item| (item, ())).collect(),
        }
    }
}

impl<T: Ord> Extend<T> for FlatSet<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        self.items.extend(iter.into_iter().map(|item| (item, ())));
    }
}
