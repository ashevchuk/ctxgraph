//! Anti-goal A2: a hook never blocks or breaks a tool call. Any error, panic
//! or missed deadline becomes "allow unchanged" plus one error log line.

use std::io::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ctxgraph_core::Result;

/// Where fail-open events are recorded.
pub trait ErrorSink: Send + Sync {
    fn record(&self, message: &str);
}

/// Appends one line per event to a file.
#[derive(Debug, Clone)]
pub struct FileErrorLog {
    path: PathBuf,
}

impl FileErrorLog {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

impl ErrorSink for FileErrorLog {
    fn record(&self, message: &str) {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let line = format!("{millis} {}\n", message.replace(['\n', '\r'], " "));
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // Logging must not fail the hook either; a write error is dropped.
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut file| file.write_all(line.as_bytes()));
    }
}

/// Runs `work` on its own thread. Returns its output, or `None` (allow)
/// after recording one line when it fails, panics or misses `deadline`. A
/// late thread is abandoned; the process exits after the hook answers.
pub fn run_fail_open<F>(
    label: &str,
    deadline: Duration,
    sink: &dyn ErrorSink,
    work: F,
) -> Option<String>
where
    F: FnOnce() -> Result<Option<String>> + Send + 'static,
{
    let (sender, receiver) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("ctxgraph-hook".to_owned())
        .spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(work));
            let _ = sender.send(outcome);
        });
    if let Err(err) = spawned {
        sink.record(&format!("{label}: cannot start worker: {err}"));
        return None;
    }
    match receiver.recv_timeout(deadline) {
        Ok(Ok(Ok(output))) => output,
        Ok(Ok(Err(err))) => {
            sink.record(&format!("{label}: {err}"));
            None
        }
        Ok(Err(panic)) => {
            let message = panic
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_owned());
            sink.record(&format!("{label}: panic: {message}"));
            None
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            sink.record(&format!(
                "{label}: deadline of {} ms exceeded",
                deadline.as_millis()
            ));
            None
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            sink.record(&format!("{label}: worker ended without an answer"));
            None
        }
    }
}
