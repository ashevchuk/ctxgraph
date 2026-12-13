//! External process plugin host (design section 5.5.3).

mod manifest;
mod plugins;
mod process;
mod rpc;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use ctxgraph_core::config::{PluginSpec, ProcessConfig};
use ctxgraph_core::plugin::Interface;
use ctxgraph_core::traits::{LoadedPlugin, PluginHost};
use ctxgraph_core::{Error, Result};

pub use manifest::{PROCESS_KIND, ProcessManifest};
pub use rpc::StderrSink;

use crate::plugins::{
    ProcessClassifier, ProcessEnricher, ProcessExtractor, ProcessPolicy, ProcessSelector, Remote,
    Timeouts,
};
use crate::process::{Launch, ProcessPlugin};

/// What loading needs besides the plugin's own entry.
#[derive(Clone)]
pub struct ProcessSettings {
    pub project_root: PathBuf,
    pub config: ProcessConfig,
    /// Receives the plugins' standard error, one line at a time.
    pub stderr: StderrSink,
}

impl std::fmt::Debug for ProcessSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessSettings")
            .field("project_root", &self.project_root)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// Loads `kind = "process"` plugins.
#[derive(Debug, Clone)]
pub struct ProcessHost {
    settings: ProcessSettings,
}

/// Identifies a running plugin: the same entry, command, options and
/// project share one process.
type ProcessKey = (String, PathBuf, Vec<String>, String, PathBuf);

/// Running plugins of this process, so rebuilding a registry does not start
/// another one.
fn running(key: ProcessKey, launch: impl FnOnce() -> Launch) -> Arc<ProcessPlugin> {
    static RUNNING: OnceLock<Mutex<HashMap<ProcessKey, Arc<ProcessPlugin>>>> = OnceLock::new();
    let mut running = RUNNING
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    running
        .entry(key)
        .or_insert_with(|| Arc::new(ProcessPlugin::new(launch())))
        .clone()
}

impl ProcessHost {
    pub fn new(settings: ProcessSettings) -> Self {
        Self { settings }
    }

    /// Loads one plugin and also returns its manifest.
    pub fn load_with_manifest(&self, spec: &PluginSpec) -> Result<(ProcessManifest, LoadedPlugin)> {
        let manifest = ProcessManifest::read(&spec.name, &spec.path)?;
        let options = serde_json::to_value(&spec.options).map_err(|err| Error::Config {
            origin: format!("[[plugins]] {:?} options", spec.name),
            message: err.to_string(),
        })?;
        let config = &self.settings.config;
        let key = (
            spec.name.clone(),
            spec.path.clone(),
            manifest.command.clone(),
            options.to_string(),
            self.settings.project_root.clone(),
        );
        let process = running(key, || Launch {
            plugin: spec.name.clone(),
            interface: manifest.interface,
            program: manifest.program(&spec.path),
            args: manifest.args().to_vec(),
            dir: spec.path.clone(),
            project_root: self.settings.project_root.clone(),
            options,
            restart_delay: Duration::from_millis(config.restart_delay_ms),
            stderr: self.settings.stderr.clone(),
        });
        let remote = Remote {
            process,
            timeouts: Timeouts {
                call: Duration::from_millis(config.call_timeout_ms),
                enrich: Duration::from_millis(config.enrich_timeout_ms),
            },
        };
        let mut loaded = LoadedPlugin::default();
        match manifest.interface {
            Interface::Classifier => loaded
                .classifiers
                .push(Box::new(ProcessClassifier::new(remote)?)),
            Interface::Selector => loaded
                .selectors
                .push(Box::new(ProcessSelector::new(remote))),
            Interface::Policy => loaded.policies.push(Box::new(ProcessPolicy::new(remote))),
            Interface::Extractor => loaded
                .extractors
                .push(Box::new(ProcessExtractor::new(remote, &manifest.version)?)),
            Interface::Enricher => loaded
                .enrichers
                .push(Box::new(ProcessEnricher::new(remote, &manifest.version)?)),
        }
        Ok((manifest, loaded))
    }
}

impl PluginHost for ProcessHost {
    fn kind(&self) -> &str {
        PROCESS_KIND
    }

    fn load(&self, spec: &PluginSpec) -> Result<LoadedPlugin> {
        self.load_with_manifest(spec).map(|(_, loaded)| loaded)
    }
}
