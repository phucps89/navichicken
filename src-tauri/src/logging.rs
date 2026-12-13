//! File logging: one file per day under `<app_data>/logs`, the last 7 kept, every
//! line passed through [`RedactingWriter`] so passwords never reach the disk.

use nc_core::RedactingWriter;
use std::io;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use tracing::Subscriber;
use tracing_appender::non_blocking::{NonBlocking, WorkerGuard};
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;

/// Log file names are `navichicken.<YYYY-MM-DD>.log`.
pub const FILE_PREFIX: &str = "navichicken";
pub const FILE_SUFFIX: &str = "log";
/// Daily files kept on disk, today's included.
pub const MAX_FILES: usize = 7;
/// Filter used when `NC_LOG` is unset or invalid (same syntax as `RUST_LOG`).
pub const DEFAULT_FILTER: &str = "info";

/// [`MakeWriter`] that wraps every writer it hands out in a [`RedactingWriter`].
///
/// `tracing-subscriber`'s fmt layer asks for a writer per event and writes the
/// whole formatted event before dropping it, and `RedactingWriter` redacts
/// complete lines and flushes the rest on drop, so each event is redacted as a
/// unit (a multi-line SQL statement included).
#[derive(Clone, Debug)]
pub struct RedactingMakeWriter<M> {
    inner: M,
}

impl<M> RedactingMakeWriter<M> {
    pub fn new(inner: M) -> Self {
        Self { inner }
    }
}

impl<'a, M: MakeWriter<'a>> MakeWriter<'a> for RedactingMakeWriter<M> {
    type Writer = RedactingWriter<M::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        RedactingWriter::new(self.inner.make_writer())
    }
}

/// The rolling, pruning file appender (pruning to [`MAX_FILES`] runs on creation
/// and on every daily rollover).
fn file_appender(logs_dir: &Path) -> io::Result<RollingFileAppender> {
    std::fs::create_dir_all(logs_dir)?;
    RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix(FILE_PREFIX)
        .filename_suffix(FILE_SUFFIX)
        .max_log_files(MAX_FILES)
        .build(logs_dir)
        .map_err(io::Error::other)
}

fn filter() -> EnvFilter {
    EnvFilter::try_from_env("NC_LOG").unwrap_or_else(|_| EnvFilter::new(DEFAULT_FILTER))
}

/// Builds the subscriber without installing it. The returned guard flushes the
/// background writer when dropped and must live as long as logging is wanted.
pub fn subscriber(logs_dir: &Path) -> io::Result<(impl Subscriber + Send + Sync, WorkerGuard)> {
    let (writer, guard): (NonBlocking, WorkerGuard) =
        tracing_appender::non_blocking(file_appender(logs_dir)?);
    let file_layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_writer(RedactingMakeWriter::new(writer));
    // Debug builds also log to stderr (redacted too) for `tauri dev`.
    let stderr_layer = cfg!(debug_assertions).then(|| {
        tracing_subscriber::fmt::layer().with_writer(RedactingMakeWriter::new(io::stderr))
    });
    let subscriber = tracing_subscriber::registry()
        .with(filter())
        .with(file_layer)
        .with(stderr_layer);
    Ok((subscriber, guard))
}

/// Holds the background writer's guard for the app's lifetime. Tauri never
/// drops managed state on exit, so [`LogGuard::finish`] is called on
/// `RunEvent::Exit` to flush the last lines.
pub struct LogGuard(Mutex<Option<WorkerGuard>>);

impl LogGuard {
    pub fn new(guard: WorkerGuard) -> Self {
        Self(Mutex::new(Some(guard)))
    }

    /// Flushes and stops the background writer (later events are dropped).
    /// Does nothing the second time.
    pub fn finish(&self) {
        let guard = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        drop(guard);
    }
}

/// Installs the global subscriber. Keep the guard alive for the whole process.
pub fn init(logs_dir: &Path) -> io::Result<WorkerGuard> {
    let (subscriber, guard) = subscriber(logs_dir)?;
    tracing::subscriber::set_global_default(subscriber).map_err(io::Error::other)?;
    Ok(guard)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log_files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(FILE_PREFIX) && n.ends_with(FILE_SUFFIX))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn log_file_never_contains_passwords() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        let (subscriber, guard) = subscriber(&logs).unwrap();
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(sql = "CREATE USER a IDENTIFIED BY 'hunter2'", "running");
            tracing::warn!("dial postgres://bob:s3cr3t@db.local/app failed");
            tracing::info!("ALTER ROLE r\nWITH PASSWORD\n'multi-line-secret'");
            tracing::debug!("below the default level");
        });
        drop(guard);
        let files = log_files(&logs);
        assert_eq!(files.len(), 1, "{files:?}");
        let text = std::fs::read_to_string(logs.join(&files[0])).unwrap();
        for secret in ["hunter2", "s3cr3t", "multi-line-secret"] {
            assert!(!text.contains(secret), "{secret} leaked: {text}");
        }
        assert!(text.contains("IDENTIFIED BY '***'"), "{text}");
        assert!(text.contains("postgres://bob:***@db.local/app"), "{text}");
        assert!(!text.contains("below the default level"), "{text}");
        assert!(text.contains(" INFO "), "{text}");
    }

    #[test]
    fn log_guard_finish_flushes_the_last_lines() {
        let dir = tempfile::tempdir().unwrap();
        let (subscriber, guard) = subscriber(dir.path()).unwrap();
        let guard = LogGuard::new(guard);
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("last words before exit");
        });
        guard.finish();
        guard.finish();
        let files = log_files(dir.path());
        let text = std::fs::read_to_string(dir.path().join(&files[0])).unwrap();
        assert!(text.contains("last words before exit"), "{text}");
    }

    #[test]
    fn keeps_at_most_seven_daily_files() {
        let dir = tempfile::tempdir().unwrap();
        for day in 1..=10 {
            let name = format!("{FILE_PREFIX}.2020-01-{day:02}.{FILE_SUFFIX}");
            std::fs::write(dir.path().join(name), b"old\n").unwrap();
        }
        std::fs::write(dir.path().join("unrelated.txt"), b"keep").unwrap();
        let (_subscriber, guard) = subscriber(dir.path()).unwrap();
        drop(guard);
        let files = log_files(dir.path());
        assert_eq!(files.len(), MAX_FILES, "{files:?}");
        assert!(dir.path().join("unrelated.txt").exists());
    }
}
