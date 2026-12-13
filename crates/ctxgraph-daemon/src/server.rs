//! The daemon's side: one listener, a task per connection, blocking work
//! on tokio's blocking pool.

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;

use crate::endpoint::Endpoint;
use crate::protocol::{
    BinaryIdentity, DaemonStatus, Envelope, HookRequest, PROTOCOL_VERSION, Request, Response,
    read_envelope_async, write_message_async,
};

/// A client that connects but sends nothing is dropped after this long.
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a stopping daemon waits for requests it is still answering.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// What the daemon does with hook requests.
pub trait Handler: Send + Sync + 'static {
    /// The text the hook prints, or `None` to let the output pass. Errors
    /// are the handler's to log; it answers like the hook would.
    fn hook(&self, request: HookRequest) -> Option<String>;

    /// Projects with warm state.
    fn projects(&self) -> Vec<PathBuf>;

    /// Background work is running; the daemon does not exit for idleness.
    fn busy(&self) -> bool {
        false
    }
}

/// Why the daemon stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Another daemon holds the lock.
    AlreadyRunning,
    Idle,
    /// A `stop` request.
    Stopped,
    /// The executable changed on disk; a current build should take over.
    Replaced,
}

struct State {
    identity: BinaryIdentity,
    handler: Arc<dyn Handler>,
    started_unix_ms: u64,
    requests: AtomicU64,
    in_flight: AtomicUsize,
    last_request: Mutex<Instant>,
    exit: Mutex<Option<Exit>>,
    shutdown: Notify,
}

impl State {
    fn stop(&self, exit: Exit) {
        self.exit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_or_insert(exit);
        self.shutdown.notify_one();
    }

    fn touch(&self) {
        *self
            .last_request
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Instant::now();
    }

    fn idle_since(&self) -> Instant {
        *self
            .last_request
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether the executable this daemon runs is still the one it started
    /// from.
    fn binary_unchanged(&self) -> bool {
        BinaryIdentity::of(&self.identity.path).is_ok_and(|now| now == self.identity)
    }
}

/// Runs the daemon until it is idle for `idle`, stopped, or replaced.
pub fn run(
    endpoint: &Endpoint,
    identity: BinaryIdentity,
    handler: Arc<dyn Handler>,
    idle: Duration,
) -> io::Result<Exit> {
    endpoint.prepare()?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&endpoint.lock)?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(Exit::AlreadyRunning),
        Err(std::fs::TryLockError::Error(err)) => return Err(err),
    }
    let state = Arc::new(State {
        identity,
        handler,
        started_unix_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
        requests: AtomicU64::new(0),
        in_flight: AtomicUsize::new(0),
        last_request: Mutex::new(Instant::now()),
        exit: Mutex::new(None),
        shutdown: Notify::new(),
    });
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(serve(endpoint, Arc::clone(&state), idle));
    drop(lock);
    result
}

async fn serve(endpoint: &Endpoint, state: Arc<State>, idle: Duration) -> io::Result<Exit> {
    let mut listener = Listener::bind(endpoint)?;
    loop {
        let idle_at = state.idle_since() + idle;
        tokio::select! {
            accepted = listener.accept() => {
                let stream = accepted?;
                let state = Arc::clone(&state);
                tokio::spawn(async move { connection(stream, state).await });
            }
            () = tokio::time::sleep_until(idle_at.into()) => {
                if state.in_flight.load(Ordering::SeqCst) == 0
                    && !state.handler.busy()
                    && state.idle_since() + idle <= Instant::now()
                {
                    state.stop(Exit::Idle);
                    break;
                }
            }
            () = state.shutdown.notified() => break,
        }
    }
    let drain_until = Instant::now() + DRAIN_TIMEOUT;
    while state.in_flight.load(Ordering::SeqCst) > 0 && Instant::now() < drain_until {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    listener.close();
    Ok(state
        .exit
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .unwrap_or(Exit::Stopped))
}

async fn connection<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S, state: Arc<State>) {
    let Ok(Ok(envelope)) =
        tokio::time::timeout(REQUEST_READ_TIMEOUT, read_envelope_async(&mut stream)).await
    else {
        return;
    };
    state.touch();
    let response = answer(envelope, &state).await;
    let _ = write_message_async(&mut stream, &response).await;
    state.touch();
}

async fn answer(envelope: Envelope, state: &Arc<State>) -> Response {
    if envelope.protocol != PROTOCOL_VERSION {
        return Response::Refused {
            reason: format!(
                "protocol {} requested, this daemon speaks {PROTOCOL_VERSION}",
                envelope.protocol
            ),
        };
    }
    if envelope.identity != state.identity {
        // Only an upgrade of this daemon's own executable ends it; a client
        // from another installation is refused and works without it.
        if !state.binary_unchanged() {
            state.stop(Exit::Replaced);
        }
        return Response::Refused {
            reason: format!(
                "this daemon runs {}, the client is {}",
                state.identity.path.display(),
                envelope.identity.path.display()
            ),
        };
    }
    match envelope.request {
        Request::Status => Response::Status(DaemonStatus {
            pid: std::process::id(),
            identity: state.identity.clone(),
            started_unix_ms: state.started_unix_ms,
            requests: state.requests.load(Ordering::SeqCst),
            projects: state.handler.projects(),
        }),
        Request::Stop => {
            state.stop(Exit::Stopped);
            Response::Stopping
        }
        Request::Hook(request) => {
            state.requests.fetch_add(1, Ordering::SeqCst);
            state.in_flight.fetch_add(1, Ordering::SeqCst);
            let handler = Arc::clone(&state.handler);
            let output = tokio::task::spawn_blocking(move || handler.hook(request))
                .await
                .unwrap_or(None);
            state.in_flight.fetch_sub(1, Ordering::SeqCst);
            Response::Hook { output }
        }
    }
}

#[cfg(unix)]
struct Listener {
    inner: tokio::net::UnixListener,
    path: PathBuf,
}

#[cfg(unix)]
impl Listener {
    fn bind(endpoint: &Endpoint) -> io::Result<Self> {
        use std::os::unix::fs::PermissionsExt as _;
        // The lock is held, so a socket file here was left by a daemon that
        // died.
        match std::fs::remove_file(&endpoint.address) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        let inner = tokio::net::UnixListener::bind(&endpoint.address)?;
        std::fs::set_permissions(&endpoint.address, std::fs::Permissions::from_mode(0o600))?;
        Ok(Self {
            inner,
            path: endpoint.address.clone(),
        })
    }

    async fn accept(&mut self) -> io::Result<tokio::net::UnixStream> {
        Ok(self.inner.accept().await?.0)
    }

    fn close(&self) {
        let _ = std::fs::remove_file(&self.path);
        // The fallback directory in the temporary directory holds only the
        // socket; the state directory keeps the lock file.
        if let Some(dir) = self.path.parent()
            && dir.starts_with(std::env::temp_dir())
        {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

#[cfg(windows)]
struct Listener {
    next: tokio::net::windows::named_pipe::NamedPipeServer,
    name: PathBuf,
}

#[cfg(windows)]
impl Listener {
    fn bind(endpoint: &Endpoint) -> io::Result<Self> {
        let next = tokio::net::windows::named_pipe::ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&endpoint.address)?;
        Ok(Self {
            next,
            name: endpoint.address.clone(),
        })
    }

    async fn accept(&mut self) -> io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
        self.next.connect().await?;
        let fresh = tokio::net::windows::named_pipe::ServerOptions::new()
            .reject_remote_clients(true)
            .create(&self.name)?;
        Ok(std::mem::replace(&mut self.next, fresh))
    }

    fn close(&self) {}
}
