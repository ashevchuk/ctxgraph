//! Claude Code hook protocol adapter. The wire format is described in
//! `docs/claude-code-hooks.md`.

pub mod settings;
mod transcript;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ctxgraph_core::event::{Decision, HookEvent, HookKind, PersistedOutput, ToolOutput};
use ctxgraph_core::journal::SessionLog;
use ctxgraph_core::traits::Host;
use ctxgraph_core::{Error, Result};
use serde::Deserialize;
use serde_json::{Value, json};

/// Claude Code keeps its files here unless the variable moves them.
pub const CLAUDE_CONFIG_DIR: &str = "CLAUDE_CONFIG_DIR";
/// Claude Code replaces a longer added context by a reference to a file
/// the model is not asked to read.
const MAX_ADDED_CONTEXT_CHARS: usize = 10_000;

/// Settings read from `[components.host.claude-code]`. The defaults match
/// Claude Code 2.1.332; overriding them adapts to format changes without a
/// new build.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClaudeCodeOptions {
    /// Tool name to JSON pointers into `tool_response` that hold the output
    /// text, in display order. A replacement goes into the first pointer and
    /// the others are emptied. Tools not listed are never replaced.
    pub text_fields: BTreeMap<String, Vec<String>>,
    /// Pointers removed from a replacement. Claude Code would otherwise show
    /// the path to the full saved output next to the replacement.
    pub drop_on_replace: Vec<String>,
    pub persisted_path_field: String,
    pub persisted_size_field: String,
    /// Tools whose name starts with this are MCP tools, whose output is a
    /// string or an array of content blocks.
    pub mcp_prefix: String,
    /// Tools the journal reports as editing, reading and running commands.
    pub edit_tools: Vec<String>,
    pub read_tools: Vec<String>,
    pub shell_tools: Vec<String>,
    /// Directory of session transcripts by project; by default `projects`
    /// under `CLAUDE_CONFIG_DIR` or `~/.claude`.
    pub projects_dir: Option<PathBuf>,
}

impl Default for ClaudeCodeOptions {
    fn default() -> Self {
        let fields = |pointers: &[&str]| pointers.iter().map(|p| (*p).to_owned()).collect();
        Self {
            text_fields: BTreeMap::from([
                ("Bash".to_owned(), fields(&["/stdout", "/stderr"])),
                ("Read".to_owned(), fields(&["/file/content"])),
                ("Grep".to_owned(), fields(&["/content"])),
            ]),
            drop_on_replace: fields(&["/persistedOutputPath", "/persistedOutputSize"]),
            persisted_path_field: "/persistedOutputPath".to_owned(),
            persisted_size_field: "/persistedOutputSize".to_owned(),
            mcp_prefix: "mcp__".to_owned(),
            edit_tools: fields(&["Edit", "Write", "MultiEdit", "NotebookEdit"]),
            read_tools: fields(&["Read"]),
            shell_tools: fields(&["Bash"]),
            projects_dir: None,
        }
    }
}

/// The Claude Code host, registered as `claude-code`.
#[derive(Debug, Clone, Default)]
pub struct ClaudeCodeHost {
    options: ClaudeCodeOptions,
}

impl ClaudeCodeHost {
    pub const NAME: &'static str = "claude-code";

    pub fn new(options: ClaudeCodeOptions) -> Self {
        Self { options }
    }

    fn is_mcp(&self, tool: &str) -> bool {
        tool.starts_with(&self.options.mcp_prefix)
    }

    fn extract_output(&self, tool: &str, response: &Value) -> Option<ToolOutput> {
        if self.is_mcp(tool) {
            return mcp_text(response).map(|text| ToolOutput {
                text,
                persisted: None,
            });
        }
        let pointers = self.options.text_fields.get(tool)?;
        let parts: Vec<&str> = pointers
            .iter()
            .filter_map(|p| response.pointer(p).and_then(Value::as_str))
            .collect();
        if parts.is_empty() {
            return None;
        }
        let text = parts
            .iter()
            .filter(|p| !p.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join("\n");
        let persisted = response
            .pointer(&self.options.persisted_path_field)
            .and_then(Value::as_str)
            .map(|path| PersistedOutput {
                path: PathBuf::from(path),
                size_bytes: response
                    .pointer(&self.options.persisted_size_field)
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            });
        Some(ToolOutput { text, persisted })
    }

    fn replacement(&self, event: &HookEvent, text: &str) -> Result<Value> {
        let tool = event.tool_name.as_deref().unwrap_or_default();
        if self.is_mcp(tool) {
            return Ok(Value::String(text.to_owned()));
        }
        let pointers =
            self.options.text_fields.get(tool).ok_or_else(|| {
                encode_error(format!("no text fields configured for tool {tool:?}"))
            })?;
        let mut response = event
            .raw
            .get("tool_response")
            .cloned()
            .ok_or_else(|| encode_error("payload has no tool_response".to_owned()))?;
        for (index, pointer) in pointers.iter().enumerate() {
            let value = if index == 0 { text } else { "" };
            match response.pointer_mut(pointer) {
                Some(slot) => *slot = Value::String(value.to_owned()),
                None if index == 0 => {
                    return Err(encode_error(format!(
                        "tool_response of {tool:?} has no field {pointer}"
                    )));
                }
                None => {}
            }
        }
        for pointer in &self.options.drop_on_replace {
            remove_pointer(&mut response, pointer);
        }
        Ok(response)
    }

    /// `<transcript dir>/<session id>/tool-results`, where Claude Code saves
    /// large outputs of this session.
    fn tool_results_dir(event: &HookEvent) -> Result<PathBuf> {
        check_session_id(&event.session_id).map_err(decode_error)?;
        let parent = transcript_path(event)?
            .parent()
            .ok_or_else(|| decode_error("transcript_path has no parent".to_owned()))?;
        Ok(parent.join(&event.session_id).join("tool-results"))
    }

    fn projects_dir(&self) -> Result<PathBuf> {
        if let Some(dir) = &self.options.projects_dir {
            return Ok(dir.clone());
        }
        let config = std::env::var_os(CLAUDE_CONFIG_DIR)
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|home| home.join(".claude")))
            .ok_or_else(|| transcript_error("cannot determine the home directory".to_owned()))?;
        Ok(config.join("projects"))
    }
}

impl Host for ClaudeCodeHost {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn decode(&self, kind: HookKind, payload: &[u8]) -> Result<HookEvent> {
        let raw: Value =
            serde_json::from_slice(payload).map_err(|err| decode_error(err.to_string()))?;
        let text = |key: &str| raw.get(key).and_then(Value::as_str).map(str::to_owned);
        let session_id = text("session_id").ok_or_else(|| decode_error("no session_id".into()))?;
        let cwd = text("cwd").ok_or_else(|| decode_error("no cwd".into()))?;
        let tool_name = text("tool_name");
        let output = match (kind, &tool_name, raw.get("tool_response")) {
            (HookKind::PostToolUse, Some(tool), Some(response)) => {
                self.extract_output(tool, response)
            }
            _ => None,
        };
        Ok(HookEvent {
            host: Self::NAME.to_owned(),
            kind,
            session_id,
            tool_use_id: text("tool_use_id"),
            tool_input: raw.get("tool_input").cloned().unwrap_or(Value::Null),
            tool_name,
            output,
            cwd: PathBuf::from(cwd),
            project_root: None,
            session_source: (kind == HookKind::SessionStart)
                .then(|| text("source"))
                .flatten(),
            raw,
        })
    }

    fn encode(&self, event: &HookEvent, decision: &Decision) -> Result<Option<String>> {
        let answer = match (decision, event.kind) {
            (Decision::Allow, _) => return Ok(None),
            (Decision::Replace { text }, HookKind::PostToolUse) => json!({
                "hookSpecificOutput": {
                    "hookEventName": "PostToolUse",
                    "updatedToolOutput": self.replacement(event, text)?,
                }
            }),
            (Decision::Deny { reason }, HookKind::PreToolUse) => json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": reason,
                }
            }),
            (Decision::AddContext { text }, HookKind::SessionStart) => {
                let chars = text.chars().count();
                if chars > MAX_ADDED_CONTEXT_CHARS {
                    return Err(encode_error(format!(
                        "{chars} characters of added context exceed the limit of \
                         {MAX_ADDED_CONTEXT_CHARS}; lower journal.budget_bytes"
                    )));
                }
                json!({
                    "hookSpecificOutput": {
                        "hookEventName": "SessionStart",
                        "additionalContext": text,
                    }
                })
            }
            (decision, kind) => {
                return Err(encode_error(format!(
                    "{decision:?} is not possible for {kind:?}"
                )));
            }
        };
        Ok(Some(answer.to_string()))
    }

    fn read_full_output(&self, event: &HookEvent) -> Result<Option<String>> {
        let Some(output) = &event.output else {
            return Ok(None);
        };
        let Some(persisted) = &output.persisted else {
            return Ok(Some(output.text.clone()));
        };
        let allowed = Self::tool_results_dir(event)?;
        // Canonical paths defeat `..` segments and symlinks pointing out.
        let dir = std::fs::canonicalize(&allowed).map_err(|err| {
            decode_error(format!(
                "tool-results directory {}: {err}",
                allowed.display()
            ))
        })?;
        let file = std::fs::canonicalize(&persisted.path).map_err(|err| {
            decode_error(format!(
                "persisted output {}: {err}",
                persisted.path.display()
            ))
        })?;
        if !file.starts_with(&dir) {
            return Err(decode_error(format!(
                "persisted output {} is outside {}",
                persisted.path.display(),
                allowed.display()
            )));
        }
        let bytes = std::fs::read(&file).map_err(|err| decode_error(err.to_string()))?;
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }

    fn session_log(&self, event: &HookEvent) -> Result<Option<SessionLog>> {
        transcript::read(transcript_path(event)?, &self.options).map(Some)
    }

    fn find_session_log(&self, session_id: &str) -> Result<Option<SessionLog>> {
        check_session_id(session_id).map_err(transcript_error)?;
        let projects = self.projects_dir()?;
        transcript::find(&projects, session_id)?
            .map(|path| transcript::read(&path, &self.options))
            .transpose()
    }
}

/// Session ids become part of file paths.
fn check_session_id(session_id: &str) -> std::result::Result<(), String> {
    let valid = !session_id.is_empty()
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if valid {
        return Ok(());
    }
    Err(format!(
        "session id {session_id:?} is not a plain identifier"
    ))
}

fn transcript_path(event: &HookEvent) -> Result<&Path> {
    event
        .raw
        .get("transcript_path")
        .and_then(Value::as_str)
        .map(Path::new)
        .ok_or_else(|| decode_error("payload has no transcript_path".to_owned()))
}

/// Text of an MCP result. Results with non-text blocks (images, resources)
/// are left alone: a text replacement would drop them.
fn mcp_text(response: &Value) -> Option<String> {
    match response {
        Value::String(text) => Some(text.clone()),
        Value::Array(blocks) => blocks
            .iter()
            .map(|block| {
                (block.get("type").and_then(Value::as_str) == Some("text"))
                    .then(|| block.get("text").and_then(Value::as_str))
                    .flatten()
            })
            .collect::<Option<Vec<&str>>>()
            .map(|texts| texts.join("\n")),
        _ => None,
    }
}

fn remove_pointer(value: &mut Value, pointer: &str) {
    let Some((parent, key)) = pointer.rsplit_once('/') else {
        return;
    };
    let key = key.replace("~1", "/").replace("~0", "~");
    if let Some(Value::Object(map)) = value.pointer_mut(parent) {
        map.remove(&key);
    }
}

fn decode_error(message: String) -> Error {
    Error::Decode {
        host: ClaudeCodeHost::NAME.to_owned(),
        message,
    }
}

fn transcript_error(message: String) -> Error {
    Error::Transcript {
        host: ClaudeCodeHost::NAME.to_owned(),
        message,
    }
}

fn encode_error(message: String) -> Error {
    Error::Encode {
        host: ClaudeCodeHost::NAME.to_owned(),
        message,
    }
}
