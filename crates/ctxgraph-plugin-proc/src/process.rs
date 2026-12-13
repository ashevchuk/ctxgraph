//! One process plugin's lifecycle: started on first use, killed on a failed
//! call, started again after a delay that doubles per consecutive failure
//! (design 5.5.3).

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ctxgraph_core::plugin::{INTERFACE_VERSION, Interface};
use ctxgraph_core::{Error, Result};
use serde_json::{Value, json};

use crate::rpc::{CallError, Connection, StderrSink};

/// The longest wait before a failed plugin is started again.
const MAX_RESTART_DELAY: Duration = Duration::from_secs(60);
/// Starting an interpreter can take longer than a call.
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(30);

/// How to start a plugin and talk to it.
#[derive(Clone)]
pub struct Launch {
    pub plugin: String,
    pub interface: Interface,
    pub program: PathBuf,
    pub args: Vec<String>,
    /// The plugin's directory; it runs there.
    pub dir: PathBuf,
    pub project_root: PathBuf,
    pub options: Value,
    pub restart_delay: Duration,
    pub stderr: StderrSink,
}

impl std::fmt::Debug for Launch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Launch")
            .field("plugin", &self.plugin)
            .field("program", &self.program)
            .field("args", &self.args)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default)]
struct State {
    connection: Option<Connection>,
    /// Consecutive failed calls.
    failures: u32,
    /// No start before this, after a failure.
    retry_at: Option<Instant>,
}

#[derive(Debug)]
pub struct ProcessPlugin {
    launch: Launch,
    state: Mutex<State>,
}

impl ProcessPlugin {
    pub fn new(launch: Launch) -> Self {
        Self {
            launch,
            state: Mutex::default(),
        }
    }

    pub fn name(&self) -> &str {
        &self.launch.plugin
    }

    fn error(&self, message: String) -> Error {
        Error::Plugin {
            name: self.launch.plugin.clone(),
            message,
        }
    }

    fn start(&self) -> Result<Connection> {
        let sink = self.launch.stderr.clone();
        let plugin = self.launch.plugin.clone();
        let stderr: StderrSink = std::sync::Arc::new(move |line: &str| {
            sink(&format!("plugin {plugin} stderr: {line}"));
        });
        let mut connection = Connection::start(
            &self.launch.program,
            &self.launch.args,
            &self.launch.dir,
            stderr,
        )
        .map_err(|err| {
            self.error(format!(
                "cannot start {}: {err}",
                self.launch.program.display()
            ))
        })?;
        let params = json!({
            "interface_version": INTERFACE_VERSION,
            "interface": self.launch.interface.name(),
            "options": self.launch.options,
            "project_root": self.launch.project_root.to_string_lossy(),
        });
        let answer = connection.call("initialize", &params, INITIALIZE_TIMEOUT);
        let interface = answer
            .as_ref()
            .ok()
            .and_then(|a| a.get("interface"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        match (answer, interface) {
            (Ok(_), Some(name)) if name == self.launch.interface.name() => Ok(connection),
            (Ok(_), other) => {
                connection.stop();
                Err(self.error(format!(
                    "initialize answered interface {other:?}, expected {:?}",
                    self.launch.interface.name()
                )))
            }
            (Err(err), _) => {
                connection.stop();
                Err(self.error(format!("initialize failed: {err}")))
            }
        }
    }

    /// Calls `method`, starting the plugin first if it is not running. A
    /// timeout, exit or protocol error kills it and counts a failure.
    pub fn call(&self, method: &str, params: &Value, timeout: Duration) -> Result<Value> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.connection.is_none() {
            if let Some(at) = state.retry_at
                && Instant::now() < at
            {
                return Err(self.error(format!(
                    "failed {} times in a row; not started again for {} ms",
                    state.failures,
                    at.saturating_duration_since(Instant::now()).as_millis()
                )));
            }
            match self.start() {
                Ok(connection) => state.connection = Some(connection),
                Err(err) => {
                    self.failed(&mut state);
                    return Err(err);
                }
            }
        }
        let connection = state.connection.as_mut().expect("started above");
        match connection.call(method, params, timeout) {
            Ok(result) => {
                state.failures = 0;
                state.retry_at = None;
                Ok(result)
            }
            Err(CallError::Remote(message)) => Err(self.error(message)),
            Err(err) => {
                if let Some(connection) = state.connection.take() {
                    connection.stop();
                }
                self.failed(&mut state);
                Err(self.error(format!("{method}: {err}")))
            }
        }
    }

    fn failed(&self, state: &mut State) {
        state.failures = state.failures.saturating_add(1);
        let doublings = state.failures.saturating_sub(1).min(16);
        let delay = self
            .launch
            .restart_delay
            .saturating_mul(1 << doublings)
            .min(MAX_RESTART_DELAY);
        state.retry_at = Some(Instant::now() + delay);
    }
}

impl Drop for ProcessPlugin {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(connection) = state.connection.take() {
            connection.stop();
        }
    }
}
