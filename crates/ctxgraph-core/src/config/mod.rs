//! Layered configuration: built-in defaults, then the user file, then the
//! project file, then environment variables. Later layers override earlier
//! ones key by key, and every effective value remembers which layer set it.

mod layers;
mod model;

pub use layers::{ConfigLayer, ConfigSource, ENV_PREFIX, ResolvedConfig, resolve};
pub use model::{
    ActionSpec, ClassifierRule, Config, DaemonConfig, GraphConfig, HookConfig, JournalConfig,
    LogConfig, McpConfig, OutputConfig, PluginSpec, PolicyRule, ProcessConfig, RetrievalTemplate,
    StorageConfig, WasmConfig,
};
