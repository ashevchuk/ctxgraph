//! The hook's side: one blocking request with a time limit.

use std::io;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use crate::endpoint::Endpoint;
use crate::protocol::{Envelope, Response, read_message, write_message};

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
fn connect(address: &Path, timeout: Duration) -> Result<Stream, CallError> {
    match Stream::connect(address) {
        Ok(stream) => {
            stream
                .set_read_timeout(Some(timeout))
                .map_err(CallError::Failed)?;
            stream
                .set_write_timeout(Some(timeout))
                .map_err(CallError::Failed)?;
            Ok(stream)
        }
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
fn connect(address: &Path, _: Duration) -> Result<Stream, CallError> {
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

/// Sends `envelope` and waits at most `timeout` for the answer.
pub fn call(
    endpoint: &Endpoint,
    envelope: &Envelope,
    timeout: Duration,
) -> Result<Response, CallError> {
    let mut stream = connect(&endpoint.address, timeout)?;
    let envelope = envelope.clone();
    let (sender, receiver) = mpsc::channel();
    // A thread bounds the exchange on every platform; a pipe opened as a
    // file has no read timeout. A thread still blocked when the hook
    // exits ends with the process.
    std::thread::Builder::new()
        .name("ctxgraph-daemon-call".to_owned())
        .spawn(move || {
            let result = write_message(&mut stream, &envelope)
                .and_then(|()| read_message::<Response>(&mut stream));
            let _ = sender.send(result);
        })
        .map_err(CallError::Failed)?;
    match receiver.recv_timeout(timeout) {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(err))
            if matches!(
                err.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) =>
        {
            Err(CallError::TimedOut)
        }
        Ok(Err(err)) => Err(CallError::Failed(err)),
        Err(_) => Err(CallError::TimedOut),
    }
}

/// Starts `exe daemon run` for `project` (whose configuration supplies the
/// `[daemon]` settings), detached so that it outlives the hook.
pub fn spawn_daemon(exe: &Path, project: &Path) -> io::Result<()> {
    let mut command = std::process::Command::new(exe);
    command
        .arg("--project")
        .arg(project)
        .args(["daemon", "run"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // Its own process group: a signal to the host's group does not
        // reach it.
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    command.spawn().map(|_| ())
}
