//! The launch panel's fields: the parts of a [`LaunchSpec`] a user edits, and
//! the text each shows.
//!
//! Reading what a user typed back into a spec is `flambe-app`'s job
//! (`flambe_app::launch::with_field`).

use crate::backend::LaunchSpec;

/// A field of the launch panel: one part of the launch config.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    serde::Serialize,
    serde::Deserialize,
    schemars::JsonSchema,
)]
pub enum LaunchField {
    /// The program's path.
    #[default]
    Program,
    /// Its arguments, as a shell would split them.
    Args,
    /// Its working directory; empty is Flambé's own.
    Cwd,
    /// Extra environment, `NAME=VALUE` pairs as a shell would split them.
    Env,
}

impl LaunchField {
    /// Every field, in the panel's order.
    pub const ALL: [LaunchField; 4] = [
        LaunchField::Program,
        LaunchField::Args,
        LaunchField::Cwd,
        LaunchField::Env,
    ];
}

/// The text a field shows, and is edited from: lists quoted so that
/// `flambe_app::launch::with_field` reads them back as they were.
///
/// ```
/// use flambe_core::{LaunchSpec, launch::{LaunchField, field_text}};
///
/// let launch = LaunchSpec::new("/bin/demo", ["two words", "-v"]).with_env("LANG", "C");
/// assert_eq!(field_text(&launch, LaunchField::Args), "'two words' -v");
/// assert_eq!(field_text(&launch, LaunchField::Env), "LANG=C");
/// assert_eq!(field_text(&launch, LaunchField::Cwd), "");
/// ```
pub fn field_text(spec: &LaunchSpec, field: LaunchField) -> String {
    match field {
        LaunchField::Program => spec.program.to_string(),
        LaunchField::Args => quoted(spec.args.iter().map(|arg| &**arg)),
        LaunchField::Cwd => spec.cwd.as_deref().unwrap_or_default().to_string(),
        LaunchField::Env => {
            let pairs: Vec<String> = spec.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
            quoted(pairs.iter().map(String::as_str))
        }
    }
}

/// Words quoted where a shell would need them, joined by spaces.
fn quoted<'a>(words: impl Iterator<Item = &'a str>) -> String {
    words.map(quote).collect::<Vec<_>>().join(" ")
}

/// A word as a shell would need it typed: as it is, unless it is empty or
/// holds a character a shell gives a meaning.
fn quote(word: &str) -> std::borrow::Cow<'_, str> {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_=+.,/:@%^".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        return word.into();
    }
    // NOTE: only a NUL makes quoting fail, and a launch config never holds one.
    shlex::try_quote(word).unwrap_or_default()
}
