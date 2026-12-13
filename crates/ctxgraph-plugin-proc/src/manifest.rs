//! `plugin.toml` of a process plugin.

use std::path::{Path, PathBuf};

use ctxgraph_core::plugin::{INTERFACE_VERSION, Interface};
use ctxgraph_core::{Error, Result};
use serde::{Deserialize, Serialize};

pub const PROCESS_KIND: &str = "process";
const MANIFEST_FILE: &str = "plugin.toml";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessManifest {
    pub name: String,
    pub version: String,
    pub kind: String,
    pub interface: Interface,
    pub interface_version: String,
    /// The program and its arguments.
    pub command: Vec<String>,
    /// What the plugin asks for; process plugins are not sandboxed, so this
    /// is informational only.
    #[serde(default)]
    pub capabilities: Vec<String>,
}

impl ProcessManifest {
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
        if manifest.kind != PROCESS_KIND {
            return Err(invalid(format!(
                "kind {:?} is not {PROCESS_KIND:?}",
                manifest.kind
            )));
        }
        if manifest.interface_version != INTERFACE_VERSION {
            return Err(invalid(format!(
                "interface version {} is not the supported {INTERFACE_VERSION}",
                manifest.interface_version
            )));
        }
        if manifest.command.first().is_none_or(String::is_empty) {
            return Err(invalid("`command` needs a program".to_owned()));
        }
        Ok(manifest)
    }

    /// The program to run: a path with a separator is taken against the
    /// plugin directory, a bare name is looked up on `PATH`.
    pub fn program(&self, dir: &Path) -> PathBuf {
        let program = Path::new(&self.command[0]);
        if program.components().count() > 1 && program.is_relative() {
            dir.join(program)
        } else {
            program.to_path_buf()
        }
    }

    pub fn args(&self) -> &[String] {
        &self.command[1..]
    }
}
