//! WASM component plugin host (design section 5.5.1).

mod grants;
mod manifest;
mod plugins;
mod runtime;

use std::path::PathBuf;

use ctxgraph_core::config::{PluginSpec, WasmConfig};
use ctxgraph_core::traits::{LoadedPlugin, PluginHost};
use ctxgraph_core::{Error, Result};

pub use grants::{Grants, granted_env_names, guest_path};
pub use manifest::{INTERFACE_VERSION, Interface, MANIFEST_FILE, PluginManifest, WASM_KIND};

use crate::plugins::{WasmClassifier, WasmEnricher, WasmExtractor, WasmPolicy, WasmSelector};
use crate::runtime::{CallContext, Runtime};

/// What loading needs besides the plugin's own entry.
#[derive(Debug, Clone)]
pub struct WasmSettings {
    /// wasmtime's compile cache.
    pub cache_dir: PathBuf,
    /// Relative granted directories are taken against it.
    pub project_root: PathBuf,
    /// The environment `env:` grants read from.
    pub env: Vec<(String, String)>,
    pub limits: WasmConfig,
}

/// Loads `kind = "wasm"` plugins.
#[derive(Debug, Clone)]
pub struct WasmHost {
    settings: WasmSettings,
}

impl WasmHost {
    pub fn new(settings: WasmSettings) -> Self {
        Self { settings }
    }

    /// Loads one plugin and also returns its manifest, for reports such as
    /// `ctxgraph plugin check`.
    pub fn load_with_manifest(&self, spec: &PluginSpec) -> Result<(PluginManifest, LoadedPlugin)> {
        let manifest = PluginManifest::read(&spec.name, &spec.path)?;
        let runtime = Runtime::shared(&self.settings.cache_dir)?;
        let component = runtime.component(&spec.name, &manifest.component_path(&spec.path))?;
        let options = serde_json::to_string(&spec.options).map_err(|err| Error::Config {
            origin: format!("[[plugins]] {:?} options", spec.name),
            message: err.to_string(),
        })?;
        let call = CallContext {
            plugin: spec.name.clone(),
            grants: Grants::parse(
                &spec.name,
                &spec.capabilities,
                &self.settings.project_root,
                &self.settings.env,
            )?,
            options: options.into(),
            fuel: self.settings.limits.fuel_per_call,
            max_memory_bytes: usize::try_from(self.settings.limits.max_memory_bytes)
                .unwrap_or(usize::MAX),
        };
        // Fail now on grants that cannot be opened rather than on each call.
        call.grants.wasi_context(&spec.name)?;
        let mut loaded = LoadedPlugin::default();
        match manifest.interface {
            Interface::Classifier => loaded
                .classifiers
                .push(Box::new(WasmClassifier::new(runtime, call, &component)?)),
            Interface::Selector => loaded
                .selectors
                .push(Box::new(WasmSelector::new(runtime, call, &component)?)),
            Interface::Policy => loaded
                .policies
                .push(Box::new(WasmPolicy::new(runtime, call, &component)?)),
            Interface::Extractor => {
                let extractor = WasmExtractor::new(runtime, call, &component, &manifest.version)?;
                loaded.extractors.push(Box::new(extractor));
            }
            Interface::Enricher => {
                let enricher = WasmEnricher::new(runtime, call, &component, &manifest.version)?;
                loaded.enrichers.push(Box::new(enricher));
            }
        }
        Ok((manifest, loaded))
    }
}

impl PluginHost for WasmHost {
    fn kind(&self) -> &str {
        WASM_KIND
    }

    fn load(&self, spec: &PluginSpec) -> Result<LoadedPlugin> {
        self.load_with_manifest(spec).map(|(_, loaded)| loaded)
    }
}
