//! Anti-goal A2: a hook never blocks or breaks a tool call. Any error, panic
//! or missed deadline becomes "allow unchanged" plus one error log line.

use std::io::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, mpsc};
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
            sink.record(&format!(
                "{label}: panic: {}",
                panic_message(panic.as_ref())
            ));
            None
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            sink.record(&deadline_message(label, deadline));
            None
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            sink.record(&format!("{label}: worker ended without an answer"));
            None
        }
    }
}

fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".to_owned())
}

fn deadline_message(label: &str, deadline: Duration) -> String {
    format!("{label}: deadline of {} ms exceeded", deadline.as_millis())
}

const RUNNING: u8 = 0;
const ANSWERING: u8 = 1;
const TIMED_OUT: u8 = 2;

/// [`run_fail_open`] for a process that answers one hook and exits: `work`
/// runs on the calling thread and its output goes to `emit`, while a
/// watchdog thread ends the process (exit status 0, nothing emitted) once
/// `deadline` has passed, counting `spent` as already gone. Work on a fresh thread pays for a new allocator arena and
/// cold memory, which made a pass-through hook a millisecond slower.
///
/// Whichever of the two first claims the answer acts: once `emit` may run,
/// the watchdog no longer exits, so an answer is never cut off halfway.
pub fn run_fail_open_or_exit<F, E>(
    label: &str,
    deadline: Duration,
    spent: Duration,
    sink: &FileErrorLog,
    work: F,
    emit: E,
) where
    F: FnOnce() -> Result<Option<String>>,
    E: FnOnce(&str),
{
    let state = Arc::new(AtomicU8::new(RUNNING));
    let watchdog = {
        let state = Arc::clone(&state);
        let sink = sink.clone();
        let message = deadline_message(label, deadline);
        let left = deadline.saturating_sub(spent);
        move || {
            std::thread::sleep(left);
            if state
                .compare_exchange(RUNNING, TIMED_OUT, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                sink.record(&message);
                std::process::exit(0);
            }
        }
    };
    if let Err(err) = std::thread::Builder::new()
        .name("ctxgraph-watchdog".to_owned())
        .spawn(watchdog)
    {
        sink.record(&format!(
            "{label}: cannot start the deadline watchdog: {err}"
        ));
        return;
    }
    let outcome = catch_unwind(AssertUnwindSafe(work));
    if state
        .compare_exchange(RUNNING, ANSWERING, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        // The watchdog won and is ending the process.
        loop {
            std::thread::park();
        }
    }
    match outcome {
        Ok(Ok(Some(output))) => emit(&output),
        Ok(Ok(None)) => {}
        Ok(Err(err)) => sink.record(&format!("{label}: {err}")),
        Err(panic) => sink.record(&format!(
            "{label}: panic: {}",
            panic_message(panic.as_ref())
        )),
    }
}
