//! The hook handing its work to the daemon, or learning that it must do
//! the work itself.

use std::path::PathBuf;
use std::time::Duration;

use ctxgraph_core::event::HookKind;
use ctxgraph_engine::Setup;
use ctxgraph_plugin_wasm::granted_env_names;

use crate::client::{CallError, call, spawn_daemon};
use crate::endpoint::Endpoint;
use crate::protocol::{
    BinaryIdentity, Envelope, HookRequest, PROTOCOL_VERSION, Request, Response, forwarded_env,
};

#[derive(Debug, PartialEq, Eq)]
pub enum Delegation {
    /// The daemon's answer: print it (or nothing).
    Answered(Option<String>),
    /// Do the work in this process; `problem` is worth a log line.
    Local { problem: Option<String> },
}

/// What the hook process knows that the daemon does not.
#[derive(Debug, Clone)]
pub struct Caller {
    /// The hook's `--project` argument.
    pub project: Option<PathBuf>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
}

fn local(problem: impl Into<Option<String>>) -> Delegation {
    Delegation::Local {
        problem: problem.into(),
    }
}

/// Asks the daemon to answer the hook, starting one when none runs.
pub fn delegate(
    setup: &Setup,
    host: &str,
    kind: HookKind,
    payload: &[u8],
    caller: Caller,
) -> Delegation {
    let config = &setup.resolved.config.daemon;
    if !config.enabled {
        return local(None);
    }
    let identity = match BinaryIdentity::current() {
        Ok(identity) => identity,
        Err(err) => return local(format!("cannot identify this executable: {err}")),
    };
    let endpoint = Endpoint::for_paths(&setup.paths);
    let granted_env: Vec<&str> = setup
        .resolved
        .config
        .plugins
        .iter()
        .flat_map(|plugin| granted_env_names(&plugin.capabilities))
        .collect();
    let envelope = Envelope {
        protocol: PROTOCOL_VERSION,
        identity: identity.clone(),
        request: Request::Hook(HookRequest {
            host: host.to_owned(),
            event: kind.name().to_owned(),
            payload: payload.to_vec(),
            project: caller.project,
            cwd: caller.cwd,
            env: forwarded_env(&caller.env, &granted_env),
        }),
    };
    match call(
        &endpoint,
        &envelope,
        Duration::from_millis(config.reply_timeout_ms),
    ) {
        Ok(Response::Hook { output }) => Delegation::Answered(output),
        // Another build: expected during an upgrade, not a problem.
        Ok(Response::Refused { .. }) => local(None),
        Ok(other) => local(format!("unexpected daemon answer {other:?}")),
        Err(CallError::NotRunning) => {
            if daemon_lock_free(&endpoint)
                && let Err(err) = spawn_daemon(&identity.path, &setup.project_root)
            {
                return local(format!("cannot start the daemon: {err}"));
            }
            local(None)
        }
        Err(err) => local(err.to_string()),
    }
}

/// Whether no daemon holds the lock, so starting one is useful. A daemon
/// that is starting holds it before it listens.
fn daemon_lock_free(endpoint: &Endpoint) -> bool {
    let Ok(file) = std::fs::OpenOptions::new().read(true).open(&endpoint.lock) else {
        // No lock file: no daemon ever ran here.
        return true;
    };
    match file.try_lock_shared() {
        Ok(()) => {
            let _ = file.unlock();
            true
        }
        Err(_) => false,
    }
}
