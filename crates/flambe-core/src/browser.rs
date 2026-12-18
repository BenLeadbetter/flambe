//! The symbol browser's state, and which functions a filter shows.
//!
//! The functions a filter shows are a stored value, [`Shown`], which
//! `flambe-app` computes off the store's thread and reports back. Until it
//! does, the browser goes on showing what the last filter showed: see
//! [`Browser::pending`].

use std::sync::Arc;

/// The browser's part of the model.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize)]
pub struct Browser {
    /// Shown are the functions whose name contains this, ignoring ASCII case.
    pub filter: Arc<str>,
    /// Shown are only the functions in the instrumented set. The list follows
    /// the set: a function leaves it once it is out of the set.
    pub only_instrumented: bool,
    /// The selected function, by address. An address rather than a row, so
    /// it survives the filter changing around it.
    pub selected: Option<u64>,
    /// Where a range of selected functions began, by address. The range is
    /// the rows listed from here to [`selected`](Browser::selected), and the
    /// instrumented set can be changed for all of it at once. `None` is no
    /// range: only the selected function.
    pub anchor: Option<u64>,
    /// The functions listed. Serialises as a count, or `"all"`.
    pub shown: Shown,
    /// The filter [`shown`](Browser::shown) answers. It trails
    /// [`filter`](Browser::filter) while a scan is running.
    pub shown_for: Arc<str>,
    /// [`shown`](Browser::shown) answers
    /// [`only_instrumented`](Browser::only_instrumented) on.
    pub shown_only_instrumented: bool,
    /// `shown` is only the first matches for `shown_for`, from a scan that is
    /// still running.
    pub partial: bool,
    /// The scan whose answer the list takes: a count of the times what the
    /// filter shows has been asked. An answer to an earlier one is dropped.
    pub scan: u64,
}

impl Browser {
    /// A scan for the filter is still running, so what is listed is not yet
    /// what the filter shows.
    pub fn pending(&self) -> bool {
        self.partial
            || self.shown_for != self.filter
            || self.shown_only_instrumented != self.only_instrumented
    }
}

/// Which of a [`FunctionList`](crate::FunctionList)'s functions are
/// listed, in list order.
///
/// A stored value. With no filter it is [`Shown::All`] and holds nothing;
/// otherwise it is the matching entries' indices, ascending. Like the list it
/// indexes it compares by identity, so `==` is a pointer comparison.
///
/// ```
/// use flambe_core::browser::Shown;
///
/// // Entries 1 and 4 of the five match.
/// let some = Shown::from(vec![1, 4]);
/// assert_eq!(some.len(5), 2);
/// assert_eq!(some.entry(1, 5), Some(4), "the second row is entry 4");
/// assert_eq!(some.row(4), Some(1), "and entry 4 is the second row");
/// ```
#[derive(Debug, Clone, Default)]
pub enum Shown {
    #[default]
    All,
    Some(Arc<[u32]>),
}

impl Shown {
    /// How many rows, of a list of `total` functions.
    pub fn len(&self, total: usize) -> usize {
        match self {
            Shown::All => total,
            Shown::Some(entries) => entries.len(),
        }
    }

    pub fn is_empty(&self, total: usize) -> bool {
        self.len(total) == 0
    }

    /// The index in the function list of the entry at `row`.
    pub fn entry(&self, row: usize, total: usize) -> Option<usize> {
        match self {
            Shown::All => (row < total).then_some(row),
            Shown::Some(entries) => entries.get(row).map(|&entry| entry as usize),
        }
    }

    /// The row the function-list entry `entry` is at, by binary search.
    pub fn row(&self, entry: usize) -> Option<usize> {
        match self {
            Shown::All => Some(entry),
            Shown::Some(entries) => entries.binary_search(&(entry as u32)).ok(),
        }
    }
}

impl From<Vec<u32>> for Shown {
    /// From entry indices, which must be ascending.
    fn from(entries: Vec<u32>) -> Shown {
        Shown::Some(entries.into())
    }
}

impl PartialEq for Shown {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Shown::All, Shown::All) => true,
            (Shown::Some(a), Shown::Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Eq for Shown {}

impl serde::Serialize for Shown {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Shown::All => serializer.serialize_str("all"),
            Shown::Some(entries) => serializer.serialize_u64(entries.len() as u64),
        }
    }
}
