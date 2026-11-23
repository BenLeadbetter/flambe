//! Shared test scaffolding.
//!
//! Every integration test file that says `mod support;` compiles all of
//! this, and most of them use only half — the scripted backend or the live
//! target, rarely both. Hence the blanket allow: "unused here" is the
//! normal case for shared scaffolding, not a smell worth a warning.
#![allow(dead_code)]

/// The scripted backend lives in the crate, behind the `testing` feature, so
/// that the crates above this one can test against it too.
#[allow(unused_imports)]
pub use flambe_acquisition::testing as fake_backend;

// Building and running the live integration target.

use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStdout, Command, Stdio};

pub struct Target {
    child: Child,
    pub pid: u32,
    /// Kept alive on purpose: dropping it closes the read end of the pipe, the
    /// target takes SIGPIPE on its next `printf`, and we end up attaching to a
    /// process that is already dead.
    _stdout: BufReader<ChildStdout>,
}

impl Target {
    /// Compile and launch the target, or explain why we could not.
    pub fn launch() -> Result<Target, String> {
        Target::launch_with(&[])
    }

    /// As [`Target::launch`], passing `args` to the target: `--fast`, or
    /// `--work N` for N iterations of work per leaf call, and `--detour` for a
    /// second caller of `flambe_probe_c`.
    pub fn launch_with(args: &[&str]) -> Result<Target, String> {
        let binary = build()?;
        let mut child = Command::new(&binary)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("launching the target: {e}"))?;

        let stdout = child.stdout.take().ok_or("target has no stdout")?;
        let mut reader = BufReader::new(stdout);
        let mut pid = 0u32;
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => return Err("target exited before it was ready".into()),
                Ok(_) => {}
                Err(e) => return Err(format!("reading from the target: {e}")),
            }
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("pid=") {
                pid = rest.parse().map_err(|_| "unparsable pid")?;
            } else if line == "ready" {
                break;
            }
        }

        Ok(Target {
            child,
            pid,
            _stdout: reader,
        })
    }
}

/// Compile the target, or explain why we could not, and return its path.
pub fn build() -> Result<std::path::PathBuf, String> {
    let dir = scratch_dir()?;
    let source = dir.join("target.c");
    std::fs::write(&source, include_str!("target.c")).map_err(|e| format!("write: {e}"))?;
    let binary = dir.join("flambe-m1-target");

    let build = Command::new("cc")
        .args(["-O0", "-g", "-fno-omit-frame-pointer", "-o"])
        .arg(&binary)
        .arg(&source)
        .output()
        .map_err(|e| format!("cc is not available: {e}"))?;
    if !build.status.success() {
        return Err(format!(
            "cc failed: {}",
            String::from_utf8_lossy(&build.stderr)
        ));
    }
    Ok(binary)
}

/// Compile the library the target opens with `--dlopen` (library.c), and
/// return its path.
pub fn build_library() -> Result<std::path::PathBuf, String> {
    let dir = scratch_dir()?;
    let source = dir.join("library.c");
    std::fs::write(&source, include_str!("library.c")).map_err(|e| format!("write: {e}"))?;
    let library = dir.join("libflambe-library.dylib");
    let build = Command::new("cc")
        .args(["-O0", "-g", "-dynamiclib", "-o"])
        .arg(&library)
        .arg(&source)
        .output()
        .map_err(|e| format!("cc is not available: {e}"))?;
    if !build.status.success() {
        return Err(format!(
            "cc failed: {}",
            String::from_utf8_lossy(&build.stderr)
        ));
    }
    Ok(library)
}

/// This test process's own directory for the target and what it writes.
pub fn scratch_dir() -> Result<std::path::PathBuf, String> {
    let dir = std::env::temp_dir().join(format!("flambe-m1-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("temp dir: {e}"))?;
    Ok(dir)
}

impl Target {
    /// How the target ended, if it has.
    pub fn exited(&mut self) -> Option<std::process::ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    /// Kill the target and wait until it is gone.
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Skip a test with a visible reason rather than failing.
///
/// Used only for "this machine cannot run this test at all" — no compiler.
/// A skip that could hide a real acquisition failure would defeat the point of
/// the test, so nothing else is allowed to reach it.
#[macro_export]
macro_rules! skip_if_unbuildable {
    ($result:expr) => {
        match $result {
            Ok(target) => target,
            Err(reason) if reason.contains("cc is not available") => {
                eprintln!("SKIPPED: {reason}");
                return;
            }
            Err(reason) => panic!("could not start the integration target: {reason}"),
        }
    };
}
