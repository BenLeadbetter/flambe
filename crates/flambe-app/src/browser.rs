//! The symbol browser's state and the one rule both the reducer and the view
//! need: which functions a filter shows.

use std::sync::Arc;

use flambe_aquisition::{FunctionEntry, FunctionList};
use serde::Serialize;

/// The browser's part of the model.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct Browser {
    /// Shown are the functions whose name contains this, ignoring ASCII case.
    pub filter: Arc<str>,
    /// The selected function, by address. An address rather than a row, so
    /// it survives the filter changing around it.
    pub selected: Option<u64>,
    /// Keys are going into the filter.
    pub editing: bool,
}

/// The functions `filter` shows, in list order.
///
/// ```
/// use flambe_app::browser::visible;
/// use flambe_aquisition::{FunctionEntry, FunctionList};
///
/// let entry = |name: &str, address| FunctionEntry { name: name.into(), address };
/// let list = FunctionList::new(
///     "demo".into(),
///     vec![entry("renderFrame", 1), entry("updateScene", 2), entry("update_nodes", 3)],
/// );
/// let names = |filter| visible(&list, filter).map(|e| &*e.name).collect::<Vec<_>>();
/// assert_eq!(names("UPDATE"), ["updateScene", "update_nodes"]);
/// assert_eq!(names("").len(), 3, "no filter shows everything");
/// assert!(names("nothing").is_empty());
/// ```
pub fn visible<'a>(
    functions: &'a FunctionList,
    filter: &'a str,
) -> impl Iterator<Item = &'a FunctionEntry> + 'a {
    functions
        .entries()
        .iter()
        .filter(move |e| contains_ignore_ascii_case(&e.name, filter))
}

/// Substring search ignoring ASCII case, without allocating: a filter runs
/// over tens of thousands of names per keystroke.
fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let (haystack, needle) = (haystack.as_bytes(), needle.as_bytes());
    needle.is_empty()
        || haystack
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}
