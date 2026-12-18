//! The rule for which functions the symbol browser's filter shows, and the
//! scan that applies it.
//!
//! A target can have hundreds of thousands of functions, so nothing here is
//! done per keypress on the store's thread. The functions a filter shows are a
//! stored value, [`Shown`], which an effect computes with [`scan`] off the
//! store's thread and reports back. Until it does, the browser goes on showing
//! what the last filter showed: see [`Browser::pending`](flambe_core::browser::Browser::pending).

use std::ops::{ControlFlow, Range};

use flambe_core as core;

use core::browser::Shown;

/// How many candidates [`scan`] tests between calls to its `progress`.
pub const SCAN_STEP: usize = 4_096;

/// Find the functions `filter` shows, among those `within` lists.
///
/// `within` is [`Shown::All`], or what a filter that `filter` extends showed:
/// a name containing `upd` contains `up`, so typing a letter need only search
/// the last scan's matches ([`narrows`] says when).
///
/// `progress` is called every [`SCAN_STEP`] candidates with the matches so
/// far. It can report them early, and it stops the scan by breaking: a scan of
/// a large binary is long enough to be overtaken by the next keypress.
///
/// Returns `None` if `progress` stopped it.
///
/// ```
/// use std::ops::ControlFlow;
/// use flambe_app::browser::scan;
/// use flambe_core::browser::Shown;
/// use flambe_core::{FunctionEntry, FunctionList};
///
/// let entry = |name: &str, address| FunctionEntry { name: name.into(), address };
/// let list = FunctionList::new(
///     "demo".into(),
///     vec![entry("renderFrame", 1), entry("updateScene", 2), entry("update_nodes", 3)],
/// );
/// let on = |_: &[u32]| ControlFlow::Continue(());
///
/// let update = scan(&list, "UPDATE", &Shown::All, on).unwrap();
/// assert_eq!(update.len(list.len()), 2);
/// assert_eq!(update.entry(0, list.len()), Some(1), "updateScene");
/// ```
pub fn scan(
    functions: &core::FunctionList,
    filter: &str,
    within: &Shown,
    progress: impl FnMut(&[u32]) -> ControlFlow<()>,
) -> Option<Shown> {
    if filter.is_empty() {
        return Some(Shown::All);
    }
    let rows = 0..within.len(functions.len());
    scan_rows(functions, filter, within, rows, progress).map(Shown::from)
}

/// [`scan`], over only these rows of `within`: the piece of a scan one thread
/// does. Returns the matching entries' indices, ascending, so the pieces of a
/// scan joined in row order are the whole of it.
///
/// ```
/// use std::ops::ControlFlow;
/// use flambe_app::browser::scan_rows;
/// use flambe_core::browser::Shown;
/// use flambe_core::{FunctionEntry, FunctionList};
///
/// let entry = |name: &str, address| FunctionEntry { name: name.into(), address };
/// let list = FunctionList::new(
///     "demo".into(),
///     vec![entry("renderFrame", 1), entry("updateScene", 2), entry("update_nodes", 3)],
/// );
/// let on = |_: &[u32]| ControlFlow::Continue(());
/// assert_eq!(scan_rows(&list, "e", &Shown::All, 0..2, on), Some(vec![0, 1]));
/// assert_eq!(scan_rows(&list, "e", &Shown::All, 2..3, on), Some(vec![2]));
/// ```
pub fn scan_rows(
    functions: &core::FunctionList,
    filter: &str,
    within: &Shown,
    rows: Range<usize>,
    mut progress: impl FnMut(&[u32]) -> ControlFlow<()>,
) -> Option<Vec<u32>> {
    let entries = functions.entries();
    let total = entries.len();
    let mut matches = Vec::new();
    for (tested, row) in rows.enumerate() {
        if tested % SCAN_STEP == 0 && tested > 0 && progress(&matches).is_break() {
            return None;
        }
        let Some(entry) = within.entry(row, total) else {
            break;
        };
        if shows(&entries[entry], filter) {
            matches.push(entry as u32);
        }
    }
    Some(matches)
}

/// Whether what `old` showed holds everything `new` shows, so a scan for `new`
/// need only search it: when `new` contains `old`.
///
/// ```
/// use flambe_app::browser::narrows;
///
/// assert!(narrows("upd", "up"), "typing a letter");
/// assert!(narrows("xUP", "up"), "at either end, in either case");
/// assert!(!narrows("u", "up"), "deleting one widens");
/// assert!(!narrows("ux", "up"));
/// ```
pub fn narrows(new: &str, old: &str) -> bool {
    contains_ignore_ascii_case(new, old)
}

/// The functions at these addresses that `filter` shows: what the browser
/// lists with only the instrumented set on.
///
/// No scan: the instrumented set is a handful of functions, and each is found
/// by binary search. An address not in the list is skipped.
///
/// ```
/// use flambe_app::browser::instrumented;
/// use flambe_core::browser::Shown;
/// use flambe_core::{FunctionEntry, FunctionList};
///
/// let entry = |name: &str, address| FunctionEntry { name: name.into(), address };
/// let list = FunctionList::new(
///     "demo".into(),
///     vec![entry("renderFrame", 1), entry("updateScene", 2), entry("update_nodes", 3)],
/// );
/// let rows = |shown: Shown| {
///     (0..shown.len(list.len()))
///         .map(|row| shown.entry(row, list.len()).unwrap())
///         .collect::<Vec<_>>()
/// };
///
/// assert_eq!(rows(instrumented(&list, [3, 1], "")), [0, 2], "in list order");
/// assert_eq!(rows(instrumented(&list, [3, 1], "UPDATE")), [2], "and filtered");
/// ```
pub fn instrumented(
    functions: &core::FunctionList,
    addresses: impl IntoIterator<Item = u64>,
    filter: &str,
) -> Shown {
    let entries = functions.entries();
    let mut matches: Vec<u32> = addresses
        .into_iter()
        .filter_map(|address| functions.position(address))
        .filter(|&entry| shows(&entries[entry], filter))
        .map(|entry| entry as u32)
        .collect();
    matches.sort_unstable();
    matches.dedup();
    Shown::from(matches)
}

/// Whether `filter` shows this function.
pub fn shows(entry: &core::FunctionEntry, filter: &str) -> bool {
    contains_ignore_ascii_case(&entry.name, filter)
}

/// The functions `filter` shows, in list order.
///
/// ```
/// use flambe_app::browser::visible;
/// use flambe_core::{FunctionEntry, FunctionList};
///
/// let entry = |name: &str, address| FunctionEntry { name: name.into(), address };
/// let list = FunctionList::new(
///     "demo".into(),
///     vec![entry("renderFrame", 1), entry("updateScene", 2), entry("update_nodes", 3)],
/// );
/// let names = |filter| visible(&list, filter).map(|e| &*e.name).collect::<Vec<_>>();
/// assert_eq!(names("UPDATE"), ["updateScene", "update_nodes"]);
/// ```
pub fn visible<'a>(
    functions: &'a core::FunctionList,
    filter: &'a str,
) -> impl Iterator<Item = &'a core::FunctionEntry> + 'a {
    functions.entries().iter().filter(move |e| shows(e, filter))
}

/// Substring search ignoring ASCII case, without allocating: a scan runs it
/// over every name in the target, which for a large C++ binary is over a
/// hundred megabytes of them.
///
/// So the names are not walked a byte at a time. `memchr` finds each place the
/// needle's first byte is, in either case, and only those are compared.
fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let (haystack, needle) = (haystack.as_bytes(), needle.as_bytes());
    let Some(&first) = needle.first() else {
        return true;
    };
    if needle.len() > haystack.len() {
        return false;
    }
    // A match cannot start where the rest of the needle would not fit.
    let starts = &haystack[..=haystack.len() - needle.len()];
    memchr::memchr2_iter(
        first.to_ascii_lowercase(),
        first.to_ascii_uppercase(),
        starts,
    )
    .any(|at| haystack[at..at + needle.len()].eq_ignore_ascii_case(needle))
}

#[cfg(test)]
mod tests {
    use super::contains_ignore_ascii_case as contains;
    use super::*;
    use flambe_core as core;

    use core::{FunctionEntry, FunctionList, browser::Browser};

    fn list() -> FunctionList {
        let entry = |name: &str, address| FunctionEntry {
            name: name.into(),
            address,
        };
        FunctionList::new(
            "demo".into(),
            vec![
                entry("renderFrame", 1),
                entry("updateScene", 2),
                entry("update_nodes", 3),
            ],
        )
    }

    fn go_on(_: &[u32]) -> ControlFlow<()> {
        ControlFlow::Continue(())
    }

    #[test]
    fn the_browser_is_pending_until_the_list_answers_the_filter() {
        let mut browser = Browser::default();
        assert!(!browser.pending());
        browser.filter = "upd".into();
        assert!(browser.pending(), "the list still answers the old filter");
        browser.shown_for = "upd".into();
        browser.partial = true;
        assert!(browser.pending(), "only the first matches have arrived");

        browser.partial = false;
        browser.only_instrumented = true;
        assert!(
            browser.pending(),
            "the list is not yet only the instrumented"
        );
        browser.shown_only_instrumented = true;
        assert!(!browser.pending());
    }

    #[test]
    fn all_shown_lists_every_entry() {
        assert_eq!(Shown::All.len(5), 5);
        assert_eq!(Shown::All.entry(3, 5), Some(3));
        assert_eq!(Shown::All.entry(5, 5), None);
    }

    #[test]
    fn an_entry_not_shown_has_no_row() {
        assert_eq!(Shown::from(vec![1, 4]).row(2), None);
    }

    #[test]
    fn shown_compares_by_identity_and_serialises_as_a_count() {
        let some = Shown::from(vec![1, 4]);
        assert_eq!(some, some.clone(), "a clone is the same scan");
        assert_ne!(some, Shown::from(vec![1, 4]));
        assert_eq!(serde_json::to_value(&some).unwrap(), serde_json::json!(2));
        assert_eq!(
            serde_json::to_value(&Shown::All).unwrap(),
            serde_json::json!("all")
        );
    }

    #[test]
    fn a_narrowing_scan_searches_only_what_was_shown() {
        let list = list();
        let update = scan(&list, "UPDATE", &Shown::All, go_on).unwrap();
        let nodes = scan(&list, "update_n", &update, go_on).unwrap();
        assert_eq!(nodes.entry(0, list.len()), Some(2), "update_nodes");
        assert_eq!(nodes.len(list.len()), 1);
    }

    #[test]
    fn a_scan_with_no_filter_shows_all() {
        assert_eq!(scan(&list(), "", &Shown::All, go_on), Some(Shown::All));
    }

    #[test]
    fn an_instrumented_address_not_in_the_list_is_skipped() {
        let list = list();
        assert!(instrumented(&list, [9], "").is_empty(list.len()));
        assert!(instrumented(&list, [], "").is_empty(list.len()));
    }

    #[test]
    fn no_filter_shows_every_function() {
        let list = list();
        assert_eq!(visible(&list, "").count(), 3);
        assert_eq!(visible(&list, "nothing").count(), 0);
    }

    #[test]
    fn a_needle_is_found_anywhere_in_either_case() {
        assert!(contains("updateScene", "UPDATE"));
        assert!(contains("updateScene", "scene"), "at the end");
        assert!(contains("updateScene", "teS"));
        assert!(contains("aab", "ab"), "after a false start");
        assert!(contains("x", "X"));
        assert!(contains("anything", ""));
        assert!(contains("", ""));
    }

    #[test]
    fn a_needle_that_is_not_there_is_not_found() {
        assert!(!contains("updateScene", "scenes"), "runs off the end");
        assert!(!contains("update", "updateScene"), "longer than the name");
        assert!(!contains("", "a"));
        assert!(!contains("a_b", "ab"));
        assert!(!contains("QString::operator[]", "{"), "`[` is not `{{`");
    }
}
