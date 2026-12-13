//! Answering one hook call: the work the `ctxgraph hook` command and the
//! daemon share.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ctxgraph_core::event::{HookEvent, HookKind};
use ctxgraph_core::{Error, Result};
use ctxgraph_graph::lock::LockFiles;

use crate::failopen::{FileErrorLog, run_fail_open};
use crate::pipeline::{Engine, GraphUpdate, HookContext, SessionStartAction};
use crate::registry::Registries;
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
        std::process::Command::new(exe)
            .arg("--project")
            .arg(&self.project_root)
            .arg("index")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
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
            .file_changed(&Registries::with_builtins(), path)
            .map(|_| ())
    }
}

/// The engine a hook runs, with the graph wired in.
pub fn hook_engine(setup: &Setup, host: &str) -> Result<Engine> {
    Ok(setup
        .engine(host, Registries::with_builtins())?
        .with_session_start(Box::new(SpawnIndexer {
            project_root: setup.project_root.clone(),
            lock_files: setup.lock_files(),
        }))
        .with_graph_update(Box::new(IndexOnEdit {
            setup: setup.clone(),
        }))
        .with_graph_lookup(setup.graph_lookup(&Registries::with_builtins())?))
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

/// Answers a hook within `deadline` (`hook.deadline_ms` when `None`);
/// errors, panics and a missed deadline are logged and answer `None`
/// (pass through).
pub fn answer(
    setup: Setup,
    host: &str,
    kind: HookKind,
    payload: Vec<u8>,
    label: &str,
    deadline: Option<Duration>,
) -> Option<String> {
    let sink = FileErrorLog::new(setup.error_log_path());
    let deadline =
        deadline.unwrap_or_else(|| Duration::from_millis(setup.resolved.config.hook.deadline_ms));
    let host = host.to_owned();
    // The root as `Setup` resolved it (canonical), so stored outputs match
    // what `purge --this-project` and other commands compute.
    let context = HookContext {
        project_dir: Some(setup.project_root.clone()),
    };
    run_fail_open(label, deadline, &sink, move || {
        hook_engine(&setup, &host)?.handle(kind, &payload, &context)
    })
}
