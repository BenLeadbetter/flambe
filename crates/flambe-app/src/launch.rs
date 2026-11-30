//! The launch config: the program Flambé runs, with its arguments, working
//! directory and extra environment (launch mode, issue #15).
//!
//! The config itself is an [`acquisition::LaunchSpec`], a value the model
//! keeps so that a program can be run again with the same instrumented set.
//! This module turns what a user typed into one.

use std::sync::Arc;

use flambe_acquisition as acquisition;

/// A launch config from its parts, as text: `env` is `NAME=VALUE` pairs.
///
/// ```
/// use flambe_app::launch::spec;
///
/// let launch = spec("/bin/demo", &["-v"], None, &["LANG=C", "EMPTY="]).unwrap();
/// assert_eq!(&*launch.program, "/bin/demo");
/// let env: Vec<_> = launch.env.iter().map(|(k, v)| (&**k, &**v)).collect();
/// assert_eq!(env, [("LANG", "C"), ("EMPTY", "")]);
/// ```
pub fn spec(
    program: &str,
    args: &[impl AsRef<str>],
    cwd: Option<&str>,
    env: &[impl AsRef<str>],
) -> Result<acquisition::LaunchSpec, Arc<str>> {
    if program.is_empty() {
        return Err("no program to launch".into());
    }
    let mut spec = acquisition::LaunchSpec::new(program, args);
    spec.cwd = cwd.filter(|cwd| !cwd.is_empty()).map(Arc::from);
    for pair in env {
        let (name, value) = env_pair(pair.as_ref())?;
        spec = spec.with_env(name, value);
    }
    if let Some(text) = spec.with_nul() {
        return Err(format!("{text:?} holds a NUL, which no program can be given").into());
    }
    Ok(spec)
}

/// `NAME=VALUE` as its name and value. The value may be empty, or hold `=`.
fn env_pair(pair: &str) -> Result<(&str, &str), Arc<str>> {
    match pair.split_once('=') {
        Some((name, value)) if !name.is_empty() => Ok((name, value)),
        _ => Err(format!("{pair:?} is not NAME=VALUE").into()),
    }
}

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
/// [`with_field`] reads them back as they were.
///
/// ```
/// use flambe_app::launch::{LaunchField, field_text, spec};
///
/// let launch = spec("/bin/demo", &["two words", "-v"], None, &["LANG=C"]).unwrap();
/// assert_eq!(field_text(&launch, LaunchField::Args), "'two words' -v");
/// assert_eq!(field_text(&launch, LaunchField::Env), "LANG=C");
/// assert_eq!(field_text(&launch, LaunchField::Cwd), "");
/// ```
pub fn field_text(spec: &acquisition::LaunchSpec, field: LaunchField) -> String {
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

/// `spec` with `field` set from `text`, as typed into the panel.
///
/// ```
/// use flambe_app::launch::{LaunchField, spec, with_field};
///
/// let launch = spec("/bin/demo", &[] as &[&str], None, &[] as &[&str]).unwrap();
/// let launch = with_field(&launch, LaunchField::Args, "'two words' -v").unwrap();
/// assert_eq!(launch.args.iter().map(|a| &**a).collect::<Vec<_>>(), ["two words", "-v"]);
/// ```
pub fn with_field(
    spec: &acquisition::LaunchSpec,
    field: LaunchField,
    text: &str,
) -> Result<acquisition::LaunchSpec, Arc<str>> {
    let mut program = spec.program.to_string();
    let mut args: Vec<String> = spec.args.iter().map(|arg| arg.to_string()).collect();
    let mut cwd = spec.cwd.as_deref().map(str::to_string);
    let mut env: Vec<String> = spec.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
    match field {
        LaunchField::Program => program = text.trim().to_string(),
        LaunchField::Args => args = split(text, "arguments")?,
        LaunchField::Cwd => cwd = Some(text.trim().to_string()),
        LaunchField::Env => env = split(text, "environment")?,
    }
    self::spec(&program, &args, cwd.as_deref(), &env)
}

/// `text` split as a shell would split it, or why it cannot be.
fn split(text: &str, what: &str) -> Result<Vec<String>, Arc<str>> {
    shlex::split(text).ok_or_else(|| format!("the {what} have an unclosed quote").into())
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

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: &[&str] = &[];

    #[test]
    fn a_spec_with_a_malformed_part_is_refused() {
        assert!(spec("/bin/demo", NONE, None, &["NOEQUALS"]).is_err());
        assert!(spec("/bin/demo", NONE, None, &["=value"]).is_err());
        assert!(spec("/bin/demo", &["a\0b"], None, NONE).is_err());
        assert!(spec("", NONE, None, NONE).is_err(), "no program");
    }

    #[test]
    fn a_field_that_does_not_parse_is_refused() {
        let launch = spec("/bin/demo", NONE, None, NONE).unwrap();
        assert!(with_field(&launch, LaunchField::Args, "'unbalanced").is_err());
        assert!(with_field(&launch, LaunchField::Env, "NOEQUALS").is_err());
    }
}
