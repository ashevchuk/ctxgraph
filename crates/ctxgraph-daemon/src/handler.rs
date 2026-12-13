//! Hook requests answered the way the `ctxgraph hook` command answers them.

use std::path::PathBuf;
use std::sync::Mutex;

use ctxgraph_core::event::HookKind;
use ctxgraph_engine::hook::{announced_project, answer};
use ctxgraph_engine::setup::project_root;
use ctxgraph_engine::{ErrorSink as _, FileErrorLog, Paths, Setup};

use crate::protocol::HookRequest;
use crate::server::Handler;

/// Loads the configuration for each request, as a hook process would.
#[derive(Debug)]
pub struct EngineHandler {
    paths: Paths,
    projects: Mutex<Vec<PathBuf>>,
}

impl EngineHandler {
    pub fn new(paths: Paths) -> Self {
        Self {
            paths,
            projects: Mutex::new(Vec::new()),
        }
    }

    fn remember(&self, root: &std::path::Path) {
        let mut projects = self
            .projects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !projects.iter().any(|p| p == root) {
            projects.push(root.to_path_buf());
        }
    }
}

impl Handler for EngineHandler {
    fn hook(&self, request: HookRequest) -> Option<String> {
        let default_log = FileErrorLog::new(self.paths.default_error_log());
        let label = format!("daemon {} {}", request.host, request.event);
        let Some(kind) = HookKind::from_name(&request.event) else {
            default_log.record(&format!("{label}: unknown event"));
            return None;
        };
        let announced = announced_project(&request.host, &request.env);
        let root = project_root(request.project, announced, request.cwd);
        let setup = match Setup::load(self.paths.clone(), root, request.env) {
            Ok(setup) => setup,
            Err(err) => {
                default_log.record(&format!("{label}: {err}"));
                return None;
            }
        };
        self.remember(&setup.project_root);
        answer(
            setup,
            &request.host,
            kind,
            request.payload.into_bytes(),
            &label,
            None,
        )
    }

    fn projects(&self) -> Vec<PathBuf> {
        self.projects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}
