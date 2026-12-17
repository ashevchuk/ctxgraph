//! Host-independent hook events and the answers returned to the host.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Hook points ctxgraph handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookKind {
    PreToolUse,
    PostToolUse,
    SessionStart,
}

impl HookKind {
    /// The command-line name: `post-tool-use`, `pre-tool-use`,
    /// `session-start`.
    pub fn name(self) -> &'static str {
        match self {
            Self::PreToolUse => "pre-tool-use",
            Self::PostToolUse => "post-tool-use",
            Self::SessionStart => "session-start",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [Self::PreToolUse, Self::PostToolUse, Self::SessionStart]
            .into_iter()
            .find(|kind| kind.name() == name)
    }
}

/// A hook payload decoded by a [`crate::traits::Host`].
#[derive(Debug, Clone)]
pub struct HookEvent {
    pub host: String,
    pub kind: HookKind,
    pub session_id: String,
    pub tool_use_id: Option<String>,
    pub tool_name: Option<String>,
    pub tool_input: serde_json::Value,
    pub output: Option<ToolOutput>,
    pub cwd: PathBuf,
    pub project_root: Option<PathBuf>,
    /// Why a session started, in the host's words (`startup`, `compact`,
    /// ...); only for [`HookKind::SessionStart`].
    pub session_source: Option<String>,
    /// The undecoded payload; hosts need it to answer in the tool's own shape.
    pub raw: serde_json::Value,
}

/// A tool's output as the model would see it, flattened to text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    pub text: String,
    /// Set when the host saved the full output to a file and `text` holds only
    /// part of it.
    pub persisted: Option<PersistedOutput>,
}

/// Full output the host saved to disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedOutput {
    pub path: PathBuf,
    pub size_bytes: u64,
}

/// The answer to a hook event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Let the host proceed unchanged.
    Allow,
    /// Show `text` to the model instead of the tool's output.
    Replace { text: String },
    /// Refuse the tool call and tell the model why.
    Deny { reason: String },
    /// Add `text` to the model's context.
    AddContext { text: String },
}

/// What a [`crate::traits::Policy`] wants done with an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Pass,
    Trim { budget: Budget },
    DenyRedirect { message: String },
    Outline { fallback: OutlineFallback },
}

/// What happens to a file that cannot be outlined, because the graph does
/// not know it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutlineFallback {
    #[default]
    Trim,
    Pass,
}

/// Byte budgets for a trimmed output. The manifest budget is separate so the
/// selection can never crowd out the manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub selection_bytes: usize,
    pub manifest_bytes: usize,
}
