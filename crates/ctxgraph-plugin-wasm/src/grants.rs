//! Capabilities granted to a plugin in its `[[plugins]]` entry, and the
//! WASI context they become (design D15).

use std::path::{Path, PathBuf};

use ctxgraph_core::{Error, Result};
use wasmtime_wasi::{FsPerms, WasiCtx, WasiCtxBuilder};

const READ: &str = "read:";
const WRITE: &str = "write:";
const ENV: &str = "env:";
const NETWORK: &str = "network";

/// What a plugin may reach. Empty by default: no files, no environment, no
/// network.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Grants {
    /// Directories and whether the plugin may write in them; each is visible
    /// to the plugin under its absolute host path.
    pub dirs: Vec<(PathBuf, bool)>,
    /// Environment variables by name with their values.
    pub env: Vec<(String, String)>,
    pub network: bool,
}

/// Names of the environment variables `capabilities` grant.
pub fn granted_env_names(capabilities: &[String]) -> impl Iterator<Item = &str> {
    capabilities.iter().filter_map(|c| c.strip_prefix(ENV))
}

impl Grants {
    /// Parses `capabilities`; relative directories are taken against
    /// `project_root` and variables are looked up in `env`.
    pub fn parse(
        plugin: &str,
        capabilities: &[String],
        project_root: &Path,
        env: &[(String, String)],
    ) -> Result<Self> {
        let invalid = |message: String| Error::Config {
            origin: format!("[[plugins]] {plugin:?} capabilities"),
            message,
        };
        let mut grants = Self::default();
        for capability in capabilities {
            if let Some(dir) = capability.strip_prefix(READ) {
                grants.dirs.push((resolve(dir, project_root), false));
            } else if let Some(dir) = capability.strip_prefix(WRITE) {
                grants.dirs.push((resolve(dir, project_root), true));
            } else if let Some(name) = capability.strip_prefix(ENV) {
                if name.is_empty() {
                    return Err(invalid("`env:` needs a variable name".to_owned()));
                }
                if let Some((_, value)) = env.iter().find(|(key, _)| key == name) {
                    grants.env.push((name.to_owned(), value.clone()));
                }
            } else if capability == NETWORK {
                grants.network = true;
            } else {
                return Err(invalid(format!(
                    "unknown capability {capability:?}; known: read:<dir>, write:<dir>, env:<NAME>, network"
                )));
            }
        }
        Ok(grants)
    }

    /// A WASI context holding exactly these grants. Standard streams are
    /// closed, so a plugin's prints go nowhere.
    pub fn wasi_context(&self, plugin: &str) -> Result<WasiCtx> {
        let mut builder = WasiCtxBuilder::new();
        for (dir, writable) in &self.dirs {
            let perms = if *writable {
                FsPerms::ReadWrite
            } else {
                FsPerms::ReadOnly
            };
            builder
                .preopened_dir(dir, guest_path(dir), perms)
                .map_err(|err| Error::Plugin {
                    name: plugin.to_owned(),
                    message: format!("cannot open granted directory {}: {err}", dir.display()),
                })?;
        }
        for (name, value) in &self.env {
            builder.env(name, value);
        }
        // TCP and UDP are set either way: wasmtime-wasi 51 documents them as
        // allowed by default, but its default turns both off.
        if self.network {
            builder
                .inherit_network()
                .allow_tcp(true)
                .allow_udp(true)
                .allow_ip_name_lookup(true);
        } else {
            builder
                .allow_tcp(false)
                .allow_udp(false)
                .allow_ip_name_lookup(false);
        }
        Ok(builder.build())
    }
}

fn resolve(dir: &str, project_root: &Path) -> PathBuf {
    let path = Path::new(dir);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        project_root.join(path)
    }
}

/// How a host path looks inside a plugin: the same absolute path with `/`
/// as the separator, since WASI resolves paths (and matches granted
/// directories) by `/` only.
pub fn guest_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if std::path::MAIN_SEPARATOR == '/' {
        text.into_owned()
    } else {
        text.replace(std::path::MAIN_SEPARATOR, "/")
    }
}
