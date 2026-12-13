//! Plugins from `[[plugins]]`, registered beside the built-ins under their
//! entry's name (design 5.5.1). A plugin loads when its registry first
//! builds it, so a hook pays only for the plugins its work uses.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

use ctxgraph_core::config::{Config, PluginSpec};
use ctxgraph_core::event::{Action, HookEvent};
use ctxgraph_core::graph::Enrichment;
use ctxgraph_core::plugin::Interface;
use ctxgraph_core::signal::{ClassifyContext, Signal};
use ctxgraph_core::traits::{
    Enricher, Extractor, LoadedPlugin, PluginHost, Policy, Selector, SignalClassifier,
};
use ctxgraph_core::{Error, Result};
use ctxgraph_plugin_proc::{PROCESS_KIND, ProcessHost, ProcessManifest, ProcessSettings};
use ctxgraph_plugin_wasm::{MANIFEST_FILE, WasmHost, WasmSettings};

use crate::failopen::{ErrorSink as _, FileErrorLog};
use crate::registry::default_selector;

use crate::registry::{ExtensionSource, Registries};
use crate::setup::Setup;

/// A plugin's implementation, shared by every build of it.
#[derive(Clone)]
enum Shared {
    Classifier(Arc<dyn SignalClassifier>),
    Selector(Arc<dyn Selector>),
    Policy(Arc<dyn Policy>),
    Extractor(Arc<dyn Extractor>),
    Enricher(Arc<dyn Enricher>),
}

struct LazyPlugin {
    host: Arc<dyn PluginHost>,
    spec: PluginSpec,
    loaded: Mutex<Option<Shared>>,
}

impl LazyPlugin {
    fn get(&self) -> Result<Shared> {
        let mut loaded = self
            .loaded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(shared) = loaded.as_ref() {
            return Ok(shared.clone());
        }
        let LoadedPlugin {
            mut classifiers,
            mut selectors,
            mut policies,
            mut extractors,
            mut enrichers,
        } = self.host.load(&self.spec)?;
        let shared = if let Some(c) = classifiers.pop() {
            Shared::Classifier(Arc::from(c))
        } else if let Some(s) = selectors.pop() {
            Shared::Selector(Arc::from(s))
        } else if let Some(p) = policies.pop() {
            Shared::Policy(Arc::from(p))
        } else if let Some(e) = extractors.pop() {
            Shared::Extractor(Arc::from(e))
        } else if let Some(e) = enrichers.pop() {
            Shared::Enricher(Arc::from(e))
        } else {
            return Err(self.error("provides no implementation".to_owned()));
        };
        *loaded = Some(shared.clone());
        Ok(shared)
    }

    /// The plugin loaded as another interface than its manifest said when
    /// it was registered: the manifest changed in between.
    fn mismatch(&self) -> Error {
        self.error("its plugin.toml changed its interface after it was registered".to_owned())
    }

    fn error(&self, message: String) -> Error {
        Error::Plugin {
            name: self.spec.name.clone(),
            message,
        }
    }
}

/// What `plugin.toml` says before the plugin is loaded: its kind and the
/// registry it belongs in.
fn kind_and_interface(spec: &PluginSpec) -> Result<(String, String)> {
    let invalid = |message: String| Error::Plugin {
        name: spec.name.clone(),
        message,
    };
    let path = spec.path.join(MANIFEST_FILE);
    let text = std::fs::read_to_string(&path)
        .map_err(|err| invalid(format!("{}: {err}", path.display())))?;
    let table: toml::Table = toml::from_str(&text)
        .map_err(|err| invalid(format!("{}: {}", path.display(), err.message())))?;
    let field = |key: &str| {
        table
            .get(key)
            .and_then(toml::Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| invalid(format!("{}: no `{key}`", path.display())))
    };
    Ok((field("kind")?, field("interface")?))
}

/// The plugin hosts by the kind they load.
fn hosts(setup: &Setup) -> BTreeMap<&'static str, Arc<dyn PluginHost>> {
    let wasm = WasmHost::new(WasmSettings {
        cache_dir: setup.paths.cache_dir.join("wasm"),
        project_root: setup.project_root.clone(),
        env: setup.env.clone(),
        limits: setup.resolved.config.wasm.clone(),
    });
    let process: Arc<dyn PluginHost> = if setup.process_plugins {
        let log = FileErrorLog::new(setup.error_log_path());
        Arc::new(ProcessHost::new(ProcessSettings {
            project_root: setup.project_root.clone(),
            config: setup.resolved.config.process.clone(),
            stderr: Arc::new(move |line: &str| log.record(line)),
        }))
    } else {
        Arc::new(StandInHost {
            config: setup.resolved.config.clone(),
        })
    };
    BTreeMap::from([
        (
            ctxgraph_plugin_wasm::WASM_KIND,
            Arc::new(wasm) as Arc<dyn PluginHost>,
        ),
        (PROCESS_KIND, process),
    ])
}

/// Process plugins where none may run (a hook answering in its own
/// process, design 5.5.3): a classifier that finds nothing, the `default`
/// selector, a policy without opinion, an extractor of no extension and an
/// enricher that fails.
struct StandInHost {
    config: Config,
}

struct NoSignals(String);

impl SignalClassifier for NoSignals {
    fn name(&self) -> &str {
        &self.0
    }

    fn classify(&self, _: &ClassifyContext<'_>, _: &str, _: &mut Vec<Signal>) {}
}

struct NoOpinion(String);

impl Policy for NoOpinion {
    fn name(&self) -> &str {
        &self.0
    }

    fn evaluate(&self, _: &HookEvent) -> Result<Option<Action>> {
        Ok(None)
    }
}

struct Unavailable(String);

impl Unavailable {
    fn error(&self) -> Error {
        Error::Plugin {
            name: self.0.clone(),
            message: "process plugins do not run in a hook without the daemon".to_owned(),
        }
    }
}

impl Extractor for Unavailable {
    fn language(&self) -> &str {
        &self.0
    }

    fn version(&self) -> &'static str {
        "unavailable"
    }

    fn extensions(&self) -> &[&str] {
        &[]
    }

    fn extract(&self, _: &std::path::Path, _: &[u8]) -> Result<ctxgraph_core::graph::FileGraph> {
        Err(self.error())
    }
}

impl Enricher for Unavailable {
    fn name(&self) -> &str {
        &self.0
    }

    fn version(&self) -> &'static str {
        "unavailable"
    }

    fn enrich(&self, _: &std::path::Path, _: Option<&str>) -> Result<Enrichment> {
        Err(self.error())
    }
}

impl PluginHost for StandInHost {
    fn kind(&self) -> &str {
        PROCESS_KIND
    }

    fn load(&self, spec: &PluginSpec) -> Result<LoadedPlugin> {
        let manifest = ProcessManifest::read(&spec.name, &spec.path)?;
        let name = spec.name.clone();
        let mut loaded = LoadedPlugin::default();
        match manifest.interface {
            Interface::Classifier => loaded.classifiers.push(Box::new(NoSignals(name))),
            Interface::Selector => loaded.selectors.push(default_selector(&self.config)?),
            Interface::Policy => loaded.policies.push(Box::new(NoOpinion(name))),
            Interface::Extractor => loaded.extractors.push(Box::new(Unavailable(name))),
            Interface::Enricher => loaded.enrichers.push(Box::new(Unavailable(name))),
        }
        Ok(loaded)
    }
}

/// Registers the enabled plugins of `setup`'s configuration.
pub fn register(registries: &mut Registries, setup: &Setup) -> Result<()> {
    let config = &setup.resolved.config;
    let enabled: Vec<&PluginSpec> = config.plugins.iter().filter(|p| p.enabled).collect();
    if enabled.is_empty() {
        return Ok(());
    }
    let hosts = hosts(setup);
    let mut names = HashSet::new();
    let mut extension_sources: Vec<ExtensionSource> = Vec::new();
    for spec in enabled {
        let origin = || format!("[[plugins]] {:?}", spec.name);
        if !names.insert(spec.name.as_str()) {
            return Err(Error::Config {
                origin: origin(),
                message: "two plugins have this name".to_owned(),
            });
        }
        let (kind, interface) = kind_and_interface(spec)?;
        let host = hosts.get(kind.as_str()).ok_or_else(|| Error::Plugin {
            name: spec.name.clone(),
            message: format!(
                "kind {kind:?} has no host; known: {}",
                hosts.keys().copied().collect::<Vec<_>>().join(", ")
            ),
        })?;
        let lazy = Arc::new(LazyPlugin {
            host: host.clone(),
            spec: spec.clone(),
            loaded: Mutex::default(),
        });
        let taken = match interface.as_str() {
            "classifier" => registries.classifiers.contains(&spec.name),
            "selector" => registries.selectors.contains(&spec.name),
            "policy" => registries.policies.contains(&spec.name),
            "extractor" => registries.extractors.contains(&spec.name),
            "enricher" => registries.enrichers.contains(&spec.name),
            other => {
                return Err(lazy.error(format!(
                    "unknown interface {other:?}; known: classifier, selector, policy, extractor, enricher"
                )));
            }
        };
        if taken {
            return Err(Error::Config {
                origin: origin(),
                message: format!("a built-in {interface} already has this name"),
            });
        }
        register_lazy(registries, lazy, &interface, &mut extension_sources);
    }
    if !extension_sources.is_empty() {
        registries.register_default_resolver(extension_sources);
    }
    Ok(())
}

/// Registers `lazy` in the registry of `interface` (already checked).
fn register_lazy(
    registries: &mut Registries,
    lazy: Arc<LazyPlugin>,
    interface: &str,
    extension_sources: &mut Vec<ExtensionSource>,
) {
    let name = lazy.spec.name.clone();
    match interface {
        "classifier" => registries.classifiers.register(
            name,
            Box::new(move |_, _| match lazy.get()? {
                Shared::Classifier(c) => Ok(Box::new(c)),
                _ => Err(lazy.mismatch()),
            }),
        ),
        "selector" => registries.selectors.register(
            name,
            Box::new(move |_, _| match lazy.get()? {
                Shared::Selector(s) => Ok(Box::new(s)),
                _ => Err(lazy.mismatch()),
            }),
        ),
        "policy" => registries.policies.register(
            name,
            Box::new(move |_, _| match lazy.get()? {
                Shared::Policy(p) => Ok(Box::new(p)),
                _ => Err(lazy.mismatch()),
            }),
        ),
        "enricher" => registries.enrichers.register(
            name,
            Box::new(move |_, _| match lazy.get()? {
                Shared::Enricher(e) => Ok(Box::new(e)),
                _ => Err(lazy.mismatch()),
            }),
        ),
        _ => {
            let factory_lazy = lazy.clone();
            registries.extractors.register(
                name,
                Box::new(move |_, _| match factory_lazy.get()? {
                    Shared::Extractor(e) => Ok(Box::new(e)),
                    _ => Err(factory_lazy.mismatch()),
                }),
            );
            extension_sources.push(Box::new(move |config: &Config| {
                if !config.graph.languages.contains(&lazy.spec.name) {
                    return Ok(Vec::new());
                }
                match lazy.get()? {
                    Shared::Extractor(e) => {
                        Ok(e.extensions().iter().map(|&x| x.to_owned()).collect())
                    }
                    _ => Err(lazy.mismatch()),
                }
            }));
        }
    }
}
