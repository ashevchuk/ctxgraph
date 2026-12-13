//! `plugin.toml`, the manifest next to a plugin's component.

use std::path::{Component, Path, PathBuf};

use ctxgraph_core::{Error, Result};
use serde::{Deserialize, Serialize};

pub const MANIFEST_FILE: &str = "plugin.toml";
/// The WIT package version this host implements.
pub const INTERFACE_VERSION: &str = "0.1.0";
pub const WASM_KIND: &str = "wasm";
const DEFAULT_COMPONENT: &str = "plugin.wasm";

/// The extension point a plugin implements; one world each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Interface {
    Classifier,
    Selector,
    Policy,
    Extractor,
}

impl Interface {
    pub fn name(self) -> &'static str {
        match self {
            Self::Classifier => "classifier",
            Self::Selector => "selector",
            Self::Policy => "policy",
            Self::Extractor => "extractor",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginManifest {
    pub name: String,
    pub version: String,
    pub kind: String,
    pub interface: Interface,
    pub interface_version: String,
    /// File name of the component, relative to the manifest.
    #[serde(default = "default_component")]
    pub component: String,
    /// What the plugin asks to be granted; informational only.
    #[serde(default)]
    pub capabilities: Vec<String>,
}

fn default_component() -> String {
    DEFAULT_COMPONENT.to_owned()
}

impl PluginManifest {
    /// Reads and checks `<dir>/plugin.toml`; errors name `plugin`.
    pub fn read(plugin: &str, dir: &Path) -> Result<Self> {
        let invalid = |message: String| Error::Plugin {
            name: plugin.to_owned(),
            message,
        };
        let path = dir.join(MANIFEST_FILE);
        let text = std::fs::read_to_string(&path)
            .map_err(|err| invalid(format!("{}: {err}", path.display())))?;
        let manifest: Self = toml::from_str(&text)
            .map_err(|err| invalid(format!("{}: {}", path.display(), err.message())))?;
        if manifest.kind != WASM_KIND {
            return Err(invalid(format!(
                "kind {:?} is not {WASM_KIND:?}",
                manifest.kind
            )));
        }
        if manifest.interface_version != INTERFACE_VERSION {
            return Err(invalid(format!(
                "interface version {} is not the supported {INTERFACE_VERSION}",
                manifest.interface_version
            )));
        }
        let mut parts = Path::new(&manifest.component).components();
        let is_file_name =
            matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none();
        if !is_file_name {
            return Err(invalid(format!(
                "component {:?} must be a file name next to {MANIFEST_FILE}",
                manifest.component
            )));
        }
        Ok(manifest)
    }

    pub fn component_path(&self, dir: &Path) -> PathBuf {
        dir.join(&self.component)
    }
}
