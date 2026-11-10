//! Logging to both sinks, and to neither stdout nor stderr.
//!
//! The TUI owns the terminal, so a single stray write would corrupt the display.
//! Everything goes to:
//!
//! * the macOS unified log, under subsystem [`SUBSYSTEM`], so a running session
//!   can be watched with
//!   `log stream --level debug --predicate 'subsystem == "dev.flambe"'`;
//! * a daily-rotated file in [`log_dir`], written from a background thread so a
//!   slow disk never stalls the UI.
//!
//! The filter comes from `FLAMBE_LOG` (`tracing_subscriber::EnvFilter` syntax) and
//! defaults to `info`.

use std::path::PathBuf;

use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

pub const SUBSYSTEM: &str = "dev.flambe";

/// `~/Library/Logs/flambe`, where Console.app looks for user logs.
pub fn log_dir() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(home) => PathBuf::from(home).join("Library/Logs/flambe"),
        None => std::env::temp_dir().join("flambe-logs"),
    }
}

/// Install the subscriber. Keep the returned guard alive for the life of the
/// process: dropping it flushes and stops the file writer.
pub fn init() -> std::io::Result<WorkerGuard> {
    let dir = log_dir();
    std::fs::create_dir_all(&dir)?;
    let (file, guard) =
        tracing_appender::non_blocking(tracing_appender::rolling::daily(&dir, "flambe.log"));

    let filter = EnvFilter::try_from_env("FLAMBE_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    let registry = tracing_subscriber::registry().with(filter).with(
        tracing_subscriber::fmt::layer()
            .with_writer(file)
            .with_ansi(false)
            .with_thread_names(true),
    );
    #[cfg(target_os = "macos")]
    let registry = registry.with(tracing_oslog::OsLogger::new(SUBSYSTEM, "default"));
    registry.init();

    install_panic_hook();
    Ok(guard)
}

/// Log a panic before it unwinds.
///
/// NOTE: `ratatui::init` later wraps this hook with one that restores the
/// terminal first, so by the time this runs the screen is usable again and the
/// default hook's message to stderr is readable rather than corrupting.
fn install_panic_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!(critical = true, "panicked: {info}");
        default(info);
    }));
}
