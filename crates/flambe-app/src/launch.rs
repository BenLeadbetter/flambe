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
///
/// assert!(spec("/bin/demo", &[] as &[&str], None, &["NOEQUALS"]).is_err());
/// assert!(spec("/bin/demo", &[] as &[&str], None, &["=value"]).is_err());
/// assert!(spec("/bin/demo", &["a\0b"], None, &[] as &[&str]).is_err());
/// assert!(spec("", &[] as &[&str], None, &[] as &[&str]).is_err());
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
