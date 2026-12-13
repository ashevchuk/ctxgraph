//! Answering one hook call: the work the `ctxgraph hook` command and the
//! daemon share.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ctxgraph_core::event::{HookEvent, HookKind};
use ctxgraph_core::{Error, Result};
use ctxgraph_graph::lock::LockFiles;

use crate::failopen::{FileErrorLog, run_fail_open_or_exit};
use crate::pipeline::{Engine, GraphUpdate, HookContext, SessionStartAction, Triage};
use crate::setup::Setup;

/// The host whose hooks announce the project in `CLAUDE_PROJECT_DIR`.
pub const CLAUDE_CODE_HOST: &str = "claude-code";
pub const CLAUDE_PROJECT_DIR: &str = "CLAUDE_PROJECT_DIR";

/// Starts `ctxgraph index` as a detached process unless an indexer is
/// already running; the hook returns without waiting for it.
#[derive(Debug)]
pub struct SpawnIndexer {
    pub project_root: PathBuf,
    pub lock_files: LockFiles,
}

impl SessionStartAction for SpawnIndexer {
    fn run(&self, _: &HookEvent) -> Result<()> {
        if self.lock_files.status()?.is_some() {
            return Ok(());
        }
        let exe = std::env::current_exe().map_err(|e| Error::Other(e.into()))?;
        crate::detach::detached_command(&exe)
            .arg("--project")
            .arg(&self.project_root)
            .arg("index")
            .spawn()
            .map(|_| ())
            .map_err(|e| Error::Other(e.into()))
    }
}

/// Re-extracts a file an agent tool changed, or queues it for a running
/// indexer.
#[derive(Debug)]
pub struct IndexOnEdit {
    pub setup: Setup,
}

impl GraphUpdate for IndexOnEdit {
    fn file_changed(&self, path: &Path) -> Result<()> {
        self.setup
            .file_changed(&self.setup.registries()?, path)
            .map(|_| ())
    }
}

/// The engine a hook runs, with the graph wired in.
pub fn hook_engine(setup: &Setup, host: &str) -> Result<Engine> {
    hook_engine_with(
        setup,
        host,
        Box::new(SpawnIndexer {
            project_root: setup.project_root.clone(),
            lock_files: setup.lock_files(),
        }),
        Box::new(IndexOnEdit {
            setup: setup.clone(),
        }),
    )
}

/// [`hook_engine`] with the session-start action and graph update given,
/// as the daemon supplies its own.
pub fn hook_engine_with(
    setup: &Setup,
    host: &str,
    session_start: Box<dyn SessionStartAction>,
    graph_update: Box<dyn GraphUpdate>,
) -> Result<Engine> {
    Ok(setup
        .engine(host, setup.registries()?)?
        .with_session_start(session_start)
        .with_graph_update(graph_update)
        .with_graph_lookup(setup.graph_lookup(setup.registries()?)?))
}

/// The project a hook call is about: `--project`, then the directory the
/// host announces, then the working directory.
pub fn announced_project(host: &str, env: &[(String, String)]) -> Option<PathBuf> {
    (host == CLAUDE_CODE_HOST)
        .then(|| {
            env.iter()
                .find(|(key, _)| key == CLAUDE_PROJECT_DIR)
                .map(|(_, value)| PathBuf::from(value))
        })
        .flatten()
}

/// Answers a hook in this process within `hook.deadline_ms`, of which
/// `spent` (asking the daemon) is already gone, passing the output to
/// `emit`. Errors and panics are logged and emit nothing (pass through); a
/// missed deadline ends the process with nothing emitted, after one log
/// line.
pub fn answer_in_process(
    setup: &Setup,
    host: &str,
    kind: HookKind,
    payload: &[u8],
    label: &str,
    spent: Duration,
    emit: impl FnOnce(&str),
) {
    let sink = FileErrorLog::new(setup.error_log_path());
    let deadline = Duration::from_millis(setup.resolved.config.hook.deadline_ms);
    let context = hook_context(setup);
    run_fail_open_or_exit(
        label,
        deadline,
        spent,
        &sink,
        || hook_engine(setup, host)?.handle(kind, payload, &context),
        emit,
    );
}

/// The answer to a call that would do nothing, worked out without the graph
/// or the store. `None` when the call has work to do, the check failed
/// (whoever then handles the call reports it), the payload is larger than
/// `output.trim_threshold_bytes`, or a plugin is among `hook.policies`.
pub fn pass_through_answer(
    setup: &Setup,
    host: &str,
    kind: HookKind,
    payload: &[u8],
) -> Option<Option<String>> {
    let config = &setup.resolved.config;
    // Such a payload can carry an output to trim; decoding it here as well
    // as in the daemon costs more than the round trip saves.
    if payload.len() > config.output.trim_threshold_bytes {
        return None;
    }
    // Loading a plugin in a fresh process costs several milliseconds; the
    // daemon keeps it loaded (design section 8).
    let plugin_policy = config.hook.policies.iter().any(|policy| {
        config
            .plugins
            .iter()
            .any(|p| p.enabled && &p.name == policy)
    });
    if plugin_policy {
        return None;
    }
    let engine = setup.engine(host, setup.registries().ok()?).ok()?;
    match engine.triage(kind, payload, &hook_context(setup)).ok()? {
        Triage::PassThrough(output) => Some(output),
        Triage::Work => None,
    }
}

fn hook_context(setup: &Setup) -> HookContext {
    // The root as `Setup` resolved it (canonical), so stored outputs match
    // what `purge --this-project` and other commands compute.
    HookContext {
        project_dir: Some(setup.project_root.clone()),
    }
}
