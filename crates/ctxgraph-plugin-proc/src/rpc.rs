//! JSON-RPC 2.0 with a child process, one message per line on its standard
//! input and output (design 5.5.3).

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Longest standard error line passed to the log.
const MAX_STDERR_LINE_CHARS: usize = 1_000;

/// Receives each line a plugin writes to standard error.
pub type StderrSink = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Debug)]
pub enum CallError {
    /// No answer within the timeout.
    Timeout,
    /// The process ended, or its output closed.
    Exited,
    /// An answer that is not JSON-RPC, or not for this call.
    Protocol(String),
    /// The plugin answered with an error; it keeps running.
    Remote(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout => f.write_str("no answer in time"),
            Self::Exited => f.write_str("the process exited"),
            Self::Protocol(message) => write!(f, "protocol error: {message}"),
            Self::Remote(message) => f.write_str(message),
        }
    }
}

/// A running plugin process.
pub struct Connection {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    next_id: u64,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("pid", &self.child.id())
            .finish_non_exhaustive()
    }
}

fn cut(line: &str) -> &str {
    match line.char_indices().nth(MAX_STDERR_LINE_CHARS) {
        Some((end, _)) => &line[..end],
        None => line,
    }
}

impl Connection {
    /// Starts `program` with `args` in `dir`; standard error lines go to
    /// `stderr`.
    pub fn start(
        program: &Path,
        args: &[String],
        dir: &Path,
        stderr: StderrSink,
    ) -> std::io::Result<Self> {
        let mut child = Command::new(program)
            .args(args)
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        let errors = child.stderr.take().expect("stderr is piped");
        let (sender, lines) = channel();
        // Readers end when the process closes its streams.
        std::thread::Builder::new()
            .name("ctxgraph-plugin-out".to_owned())
            .spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            })?;
        std::thread::Builder::new()
            .name("ctxgraph-plugin-err".to_owned())
            .spawn(move || {
                for line in BufReader::new(errors).lines() {
                    let Ok(line) = line else { break };
                    stderr(cut(&line));
                }
            })?;
        Ok(Self {
            child,
            stdin,
            lines,
            next_id: 1,
        })
    }

    /// Calls `method` and waits at most `timeout` for its answer.
    pub fn call(
        &mut self,
        method: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<Value, CallError> {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let mut line = request.to_string();
        line.push('\n');
        if self
            .stdin
            .write_all(line.as_bytes())
            .and_then(|()| self.stdin.flush())
            .is_err()
        {
            return Err(CallError::Exited);
        }
        let deadline = Instant::now() + timeout;
        let text = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(text) if text.trim().is_empty() => {}
                Ok(text) => break text,
                Err(RecvTimeoutError::Timeout) => return Err(CallError::Timeout),
                Err(RecvTimeoutError::Disconnected) => return Err(CallError::Exited),
            }
        };
        let answer: Value = serde_json::from_str(&text)
            .map_err(|err| CallError::Protocol(format!("not JSON: {err}: {}", cut(&text))))?;
        if answer.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || answer.get("id") != Some(&json!(id))
        {
            return Err(CallError::Protocol(format!(
                "expected the answer to request {id}: {}",
                cut(&text)
            )));
        }
        if let Some(error) = answer.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("error without a message");
            return Err(CallError::Remote(message.to_owned()));
        }
        answer.get("result").cloned().ok_or_else(|| {
            CallError::Protocol("an answer with neither result nor error".to_owned())
        })
    }

    /// Ends the process: closing its input asks it to exit, a kill makes
    /// sure.
    pub fn stop(mut self) {
        drop(self.stdin);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
