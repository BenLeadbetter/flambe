//! A module's functions, as the symbol browser lists them.
//!
//! Reading them from a binary on disk is acquisition's job
//! (`flambe_acquisition::read_functions`); the list it reads is a stored value.

use std::sync::Arc;

/// One function in a module: a row of the symbol browser.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FunctionEntry {
    /// Demangled, without the Mach-O underscore.
    pub name: Arc<str>,
    /// Runtime address in the target, which is what instrumenting takes.
    pub address: u64,
}

/// Every function in one module, sorted by name: what the symbol browser
/// lists.
///
/// A stored value that compares by identity, not contents. A Rust binary has
/// tens of thousands of functions, and the model is compared on every change,
/// so `==` is a pointer comparison: two lists are equal when they are the same
/// read. It serialises as a summary, never the names, so a remote client's
/// view of the model stays small.
#[derive(Clone)]
pub struct FunctionList {
    module: Arc<str>,
    /// Where the module was when its addresses were read: what to take from
    /// an entry's address for its offset into the module.
    base: u64,
    entries: Arc<[FunctionEntry]>,
    /// Indices into `entries`, sorted by address: what [`position`] searches.
    ///
    /// [`position`]: FunctionList::position
    by_address: Arc<[u32]>,
}

impl FunctionList {
    /// Deduplicate by address, keeping the first name in `entries` order, then
    /// sort by name.
    ///
    /// ```
    /// use flambe_core::{FunctionEntry, FunctionList};
    ///
    /// let entry = |name: &str, address| FunctionEntry { name: name.into(), address };
    /// let list = FunctionList::new(
    ///     "demo".into(),
    ///     vec![entry("zeta", 0x20), entry("beta", 0x10), entry("alias", 0x20)],
    /// );
    /// let names: Vec<&str> = list.entries().iter().map(|e| &*e.name).collect();
    /// assert_eq!(names, ["beta", "zeta"], "`alias` came after `zeta` at 0x20");
    /// ```
    pub fn new(module: Arc<str>, mut entries: Vec<FunctionEntry>) -> FunctionList {
        // NOTE: a stable sort keeps an address's names in `entries` order, so
        // the dedup keeps the first.
        entries.sort_by_key(|e| e.address);
        entries.dedup_by_key(|e| e.address);
        entries.sort_by(|a, b| a.name.cmp(&b.name).then(a.address.cmp(&b.address)));
        let mut by_address: Vec<u32> = (0..entries.len() as u32).collect();
        by_address.sort_unstable_by_key(|&i| entries[i as usize].address);
        FunctionList {
            module,
            base: 0,
            entries: entries.into(),
            by_address: by_address.into(),
        }
    }

    /// The same list, its addresses read with the module at `base`.
    ///
    /// An entry's offset into its module is its address less the base, the
    /// same in every run of the program wherever the module was loaded.
    ///
    /// ```
    /// use flambe_core::{FunctionEntry, FunctionList};
    ///
    /// let entry = FunctionEntry { name: "f".into(), address: 0x1_0000_3f5c };
    /// let list = FunctionList::new("demo".into(), vec![entry]).with_base(0x1_0000_0000);
    /// assert_eq!(list.base(), 0x1_0000_0000);
    /// assert_eq!(list.entries()[0].address - list.base(), 0x3f5c);
    /// ```
    pub fn with_base(mut self, base: u64) -> FunctionList {
        self.base = base;
        self
    }

    pub fn base(&self) -> u64 {
        self.base
    }

    /// Where the function at `address` is in [`entries`](FunctionList::entries),
    /// by binary search: a list can be hundreds of thousands long, and this is
    /// asked on every keypress in the symbol browser.
    ///
    /// ```
    /// use flambe_core::{FunctionEntry, FunctionList};
    ///
    /// let entry = |name: &str, address| FunctionEntry { name: name.into(), address };
    /// let list = FunctionList::new("demo".into(), vec![entry("b", 0x10), entry("a", 0x20)]);
    /// assert_eq!(list.position(0x20), Some(0), "`a` sorts first");
    /// assert_eq!(list.position(0x10), Some(1));
    /// assert_eq!(list.position(0x18), None, "only a function's own address");
    /// ```
    pub fn position(&self, address: u64) -> Option<usize> {
        let at = |i: &u32| self.entries[*i as usize].address;
        let found = self.by_address.binary_search_by_key(&address, at).ok()?;
        Some(self.by_address[found] as usize)
    }

    pub fn module(&self) -> &Arc<str> {
        &self.module
    }

    pub fn entries(&self) -> &[FunctionEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl std::fmt::Debug for FunctionList {
    /// A summary, as it serialises: a model in a failed assertion or a log
    /// line should not print every function in the target.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FunctionList")
            .field("module", &self.module)
            .field("count", &self.entries.len())
            .finish()
    }
}

impl PartialEq for FunctionList {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.entries, &other.entries) && self.base == other.base
    }
}

impl Eq for FunctionList {}

impl serde::Serialize for FunctionList {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;

        let mut summary = serializer.serialize_struct("FunctionList", 3)?;
        summary.serialize_field("module", &self.module)?;
        summary.serialize_field("base", &self.base)?;
        summary.serialize_field("count", &self.entries.len())?;
        summary.end()
    }
}
