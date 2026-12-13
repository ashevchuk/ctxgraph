//! The hook's side: one blocking request with a time limit.

use std::io;
use std::path::Path;
#[cfg(windows)]
use std::sync::mpsc;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

use crate::endpoint::Endpoint;
use crate::protocol::{Envelope, Response, read_message, write_envelope};

#[derive(Debug)]
pub enum CallError {
    /// No daemon listens; starting one is up to the caller.
    NotRunning,
    /// The daemon did not answer in time (or every pipe instance was busy).
    TimedOut,
    Failed(io::Error),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRunning => f.write_str("no daemon is running"),
            Self::TimedOut => f.write_str("the daemon did not answer in time"),
            Self::Failed(err) => write!(f, "talking to the daemon failed: {err}"),
        }
    }
}

impl std::error::Error for CallError {}

#[cfg(unix)]
type Stream = std::os::unix::net::UnixStream;
#[cfg(windows)]
type Stream = std::fs::File;

#[cfg(unix)]
fn connect(address: &Path) -> Result<Stream, CallError> {
    match Stream::connect(address) {
        Ok(stream) => Ok(stream),
        // A socket file without a listener is left by a daemon that died.
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            Err(CallError::NotRunning)
        }
        Err(err) => Err(CallError::Failed(err)),
    }
}

/// `ERROR_PIPE_BUSY`: every instance of the pipe is serving a client.
#[cfg(windows)]
const ERROR_PIPE_BUSY: i32 = 231;

#[cfg(windows)]
fn connect(address: &Path) -> Result<Stream, CallError> {
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(address)
    {
        Ok(file) => Ok(file),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Err(CallError::NotRunning),
        Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) => Err(CallError::TimedOut),
        Err(err) => Err(CallError::Failed(err)),
    }
}

fn classify(err: io::Error) -> CallError {
    if matches!(
        err.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    ) {
        CallError::TimedOut
    } else {
        CallError::Failed(err)
    }
}

/// A socket whose every read and write must finish by one deadline, so the
/// whole exchange is bounded, not each call.
#[cfg(unix)]
struct Bounded {
    stream: Stream,
    deadline: Instant,
}

#[cfg(unix)]
impl Bounded {
    fn arm(&self, set: impl Fn(&Stream, Option<Duration>) -> io::Result<()>) -> io::Result<()> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match set(&self.stream, Some(left)) {
            // macOS and the BSDs refuse to set a timeout on a socket whose
            // peer has closed it, as the daemon does after answering. Its
            // answer or end of stream is then already buffered, so the read
            // cannot block.
            Err(err) if err.kind() == io::ErrorKind::InvalidInput => Ok(()),
            other => other,
        }
    }
}

#[cfg(unix)]
impl io::Read for Bounded {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.arm(Stream::set_read_timeout)?;
        self.stream.read(buf)
    }
}

#[cfg(unix)]
impl io::Write for Bounded {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.arm(Stream::set_write_timeout)?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// Sends `envelope` and waits at most `timeout` for the answer.
#[cfg(unix)]
pub fn call(
    endpoint: &Endpoint,
    envelope: &Envelope,
    timeout: Duration,
) -> Result<Response, CallError> {
    let deadline = Instant::now() + timeout;
    let mut stream = Bounded {
        stream: connect(&endpoint.address)?,
        deadline,
    };
    write_envelope(&mut stream, envelope).map_err(classify)?;
    read_message::<Response>(&mut stream).map_err(classify)
}

/// Sends `envelope` and waits at most `timeout` for the answer. A pipe
/// opened as a file has no timeouts, so a thread bounds the exchange; one
/// still blocked when the hook exits ends with the process.
#[cfg(windows)]
pub fn call(
    endpoint: &Endpoint,
    envelope: &Envelope,
    timeout: Duration,
) -> Result<Response, CallError> {
    let mut stream = connect(&endpoint.address)?;
    let envelope = envelope.clone();
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("ctxgraph-daemon-call".to_owned())
        .spawn(move || {
            let result = write_envelope(&mut stream, &envelope)
                .and_then(|()| read_message::<Response>(&mut stream));
            let _ = sender.send(result);
        })
        .map_err(CallError::Failed)?;
    match receiver.recv_timeout(timeout) {
        Ok(result) => result.map_err(classify),
        Err(_) => Err(CallError::TimedOut),
    }
}

/// Starts `exe daemon run` for `project` (whose configuration supplies the
/// `[daemon]` settings), detached so that it outlives the hook.
pub fn spawn_daemon(exe: &Path, project: &Path) -> io::Result<()> {
    ctxgraph_engine::detach::detached_command(exe)
        .arg("--project")
        .arg(project)
        .args(["daemon", "run"])
        .spawn()
        .map(|_| ())
}
