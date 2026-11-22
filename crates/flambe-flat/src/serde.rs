//! Serialising flat maps.

/// Serialise a [`FlatMap`](crate::FlatMap) as a map, whatever it holds, as a
/// `BTreeMap` is. Use it as `#[serde(serialize_with = "flambe_flat::serde::as_map")]`.
///
/// litemap's own `Serialize` writes a sequence of pairs to a human-readable
/// format when the first key is not a number or a string, and an empty map has
/// no first key. So an empty map would go out as `[]` and a full one as `{…}`,
/// and a reader of the JSON would see the field change type.
///
/// ```
/// use flambe_flat::FlatMap;
///
/// #[derive(serde::Serialize)]
/// struct Summary {
///     #[serde(serialize_with = "flambe_flat::serde::as_map")]
///     names: FlatMap<u32, &'static str>,
/// }
///
/// let empty = Summary { names: FlatMap::default() };
/// assert_eq!(serde_json::to_string(&empty)?, r#"{"names":{}}"#);
///
/// let named = Summary { names: [(259, "main")].into_iter().collect() };
/// assert_eq!(serde_json::to_string(&named)?, r#"{"names":{"259":"main"}}"#);
/// # Ok::<_, serde_json::Error>(())
/// ```
pub fn as_map<K, V, S>(map: &crate::FlatMap<K, V>, serializer: S) -> Result<S::Ok, S::Error>
where
    K: ::serde::Serialize,
    V: ::serde::Serialize,
    S: ::serde::Serializer,
{
    serializer.collect_map(map.iter())
}
