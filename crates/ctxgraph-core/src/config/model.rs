//! Typed configuration. Every field has a built-in default.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use toml::Table;

use crate::event::{Action, Budget, OutlineFallback};
use crate::graph::{
    BUILTIN_LIBRARY_METHODS, DEFAULT_MAX_PATH_FANOUT, DEFAULT_MAX_REFERENCE_CANDIDATES,
    DEFAULT_REFERENCE_SCOPES, ReferenceRules, ReferenceScope, library_methods,
};
use crate::signal::Severity;

const DEFAULT_HOOK_DEADLINE_MS: u64 = 2_000;
const DEFAULT_TRIM_THRESHOLD_BYTES: usize = 16 * 1024;
const DEFAULT_SELECTION_BUDGET_BYTES: usize = 6 * 1024;
const DEFAULT_MANIFEST_BUDGET_BYTES: usize = 2 * 1024;
/// Below the 10,000 characters Claude Code accepts as added context.
/// The host shows only a preview of such an output, so even a long selection
/// replaces less than the agent asked for.
const DEFAULT_PERSISTED_SELECTION_BYTES: usize = 16 * 1024;
/// Commands that print text the agent chose: files, parts of files, matches
/// and diffs. They count at the start of a command and after a pipe, where
/// they already shorten another command's output.
const READING_COMMANDS: &str = r"(?:^|[;&|(\n]|\bxargs\s|-exec\s)\s*(?:sudo\s+)?(?:cat|sed\s+-n|head|tail|nl|awk|bat|less|grep|egrep|rg|jq|diff|git\s+(?:-C\s+\S+\s+)?(?:diff|show|log|blame|grep)|gh\s+pr\s+diff)\b";
const DEFAULT_JOURNAL_BUDGET_BYTES: usize = 6_000;
const DEFAULT_CHUNK_LINES: usize = 40;
const DEFAULT_PARALLEL_MIN_LINES: usize = 4096;
const DEFAULT_MAX_MEAN_LINE_BYTES: u64 = 500;
const DEFAULT_MAX_INDEXED_FILE_BYTES: u64 = 1024 * 1024;
const DEFAULT_STALE_LOCK_SECS: u64 = 120;
const DEFAULT_OUTLINE_MAX_ENTRIES: usize = 300;
/// Searching 1,000 lines costs about a millisecond; a 1 MB cargo log has
/// about 18,000 hidden signal and context lines.
const DEFAULT_MAX_MENTION_LINES: usize = 1_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub hook: HookConfig,
    pub output: OutputConfig,
    /// Rules in priority order; the first matching rule wins.
    pub policy: Vec<PolicyRule>,
    pub storage: StorageConfig,
    pub log: LogConfig,
    pub graph: GraphConfig,
    pub journal: JournalConfig,
    pub mcp: McpConfig,
    pub daemon: DaemonConfig,
    pub wasm: WasmConfig,
    pub process: ProcessConfig,
    pub plugins: Vec<PluginSpec>,
    /// Options for implementations, keyed by kind (`selector`, `store`, ...)
    /// and then by the name they are registered under. Each table is passed
    /// to that implementation unchanged.
    pub components: BTreeMap<String, BTreeMap<String, Table>>,
    /// Classifiers defined by regular expressions.
    pub classifier: Vec<ClassifierRule>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hook: HookConfig::default(),
            output: OutputConfig::default(),
            policy: vec![
                PolicyRule {
                    name: Some("outline-large-file-read".to_owned()),
                    tools: vec!["Read".to_owned()],
                    command: None,
                    except_command: None,
                    paths: Vec::new(),
                    without_input: vec!["offset".to_owned(), "limit".to_owned()],
                    min_output_bytes: None,
                    persisted: None,
                    action: ActionSpec::Outline {
                        fallback: OutlineFallback::Pass,
                    },
                },
                PolicyRule {
                    name: Some("keep-read-text".to_owned()),
                    tools: vec!["Read".to_owned()],
                    command: None,
                    except_command: None,
                    paths: Vec::new(),
                    without_input: Vec::new(),
                    min_output_bytes: None,
                    persisted: None,
                    action: ActionSpec::Pass,
                },
                PolicyRule {
                    name: Some("trim-persisted-output".to_owned()),
                    tools: vec!["*".to_owned()],
                    command: None,
                    except_command: None,
                    paths: Vec::new(),
                    without_input: Vec::new(),
                    min_output_bytes: None,
                    persisted: Some(true),
                    action: ActionSpec::Trim {
                        selection_budget_bytes: Some(DEFAULT_PERSISTED_SELECTION_BYTES),
                        manifest_budget_bytes: None,
                    },
                },
                PolicyRule {
                    name: Some("trim-large-output".to_owned()),
                    tools: vec!["*".to_owned()],
                    command: None,
                    except_command: Some(READING_COMMANDS.to_owned()),
                    paths: Vec::new(),
                    without_input: Vec::new(),
                    min_output_bytes: None,
                    persisted: None,
                    action: ActionSpec::Trim {
                        selection_budget_bytes: None,
                        manifest_budget_bytes: None,
                    },
                },
            ],
            storage: StorageConfig::default(),
            log: LogConfig::default(),
            graph: GraphConfig::default(),
            journal: JournalConfig::default(),
            mcp: McpConfig::default(),
            daemon: DaemonConfig::default(),
            wasm: WasmConfig::default(),
            process: ProcessConfig::default(),
            plugins: Vec::new(),
            components: BTreeMap::new(),
            classifier: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HookConfig {
    /// After this long the hook gives up and lets the host proceed unchanged.
    pub deadline_ms: u64,
    /// Policies by name, asked in order; the first with an opinion decides.
    pub policies: Vec<String>,
    /// Regular expressions for shell commands whose output is never trimmed.
    pub exempt_commands: Vec<String>,
    /// Tool name globs whose output is never trimmed.
    pub exempt_tools: Vec<String>,
}

impl Default for HookConfig {
    fn default() -> Self {
        Self {
            deadline_ms: DEFAULT_HOOK_DEADLINE_MS,
            policies: vec!["rules".to_owned()],
            exempt_commands: vec![r"^\s*(\S*/)?ctxgraph(\.exe)?(\s|$)".to_owned()],
            exempt_tools: vec![
                "mcp__ctxgraph__*".to_owned(),
                "mcp__*_ctxgraph__*".to_owned(),
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OutputConfig {
    /// Outputs up to this size pass through untouched.
    pub trim_threshold_bytes: usize,
    pub selection_budget_bytes: usize,
    pub manifest_budget_bytes: usize,
    pub chunk_lines: usize,
    /// Outputs with at least this many lines are classified on several
    /// threads.
    pub parallel_min_lines: usize,
    /// Most threads used to classify one output; 0 means one per CPU.
    pub max_threads: usize,
    pub chunker: String,
    /// Classifiers by name, in the order they run.
    pub classifiers: Vec<String>,
    pub selector: String,
    pub renderer: String,
    /// Ways to fetch hidden lines, shown in every manifest.
    pub retrieval: Vec<RetrievalTemplate>,
}

/// A retrieval hint; `{source}` in `call` is replaced by the source id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetrievalTemplate {
    pub label: String,
    pub call: String,
}

impl OutputConfig {
    pub fn default_budget(&self) -> Budget {
        Budget {
            selection_bytes: self.selection_budget_bytes,
            manifest_bytes: self.manifest_budget_bytes,
        }
    }
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            trim_threshold_bytes: DEFAULT_TRIM_THRESHOLD_BYTES,
            selection_budget_bytes: DEFAULT_SELECTION_BUDGET_BYTES,
            manifest_budget_bytes: DEFAULT_MANIFEST_BUDGET_BYTES,
            chunk_lines: DEFAULT_CHUNK_LINES,
            parallel_min_lines: DEFAULT_PARALLEL_MIN_LINES,
            max_threads: 0,
            chunker: "lines".to_owned(),
            classifiers: [
                "cargo", "gcc", "cmake", "pytest", "python", "tsc", "eslint", "jest", "node",
                "generic",
            ]
            .map(str::to_owned)
            .to_vec(),
            selector: "default".to_owned(),
            renderer: "default".to_owned(),
            retrieval: vec![
                RetrievalTemplate {
                    label: "Lines".to_owned(),
                    call: "ctxgraph show {source} --lines A-B".to_owned(),
                },
                RetrievalTemplate {
                    label: "Search".to_owned(),
                    call: "ctxgraph search \"<text>\" --source {source}".to_owned(),
                },
            ],
        }
    }
}

/// One policy rule. All given conditions must match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Tool names; `*` matches any tool.
    #[serde(default = "any_tool")]
    pub tools: Vec<String>,
    /// Regular expression matched against the shell command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Regular expression the shell command must not match. Asked last and
    /// compiled on first use, so calls the other conditions rule out do not
    /// pay for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub except_command: Option<String>,
    /// Glob patterns matched against file paths in the tool input.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Tool input keys that must be absent, e.g. `offset` and `limit` to
    /// match a Read of a whole file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub without_input: Vec<String>,
    /// Overrides `output.trim_threshold_bytes` for this rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_output_bytes: Option<usize>,
    /// Whether the host must have saved the output to a file, leaving only
    /// a preview of it for the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persisted: Option<bool>,
    pub action: ActionSpec,
}

fn any_tool() -> Vec<String> {
    vec!["*".to_owned()]
}

/// The configured form of an [`Action`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ActionSpec {
    Pass,
    Trim {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selection_budget_bytes: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        manifest_budget_bytes: Option<usize>,
    },
    DenyRedirect {
        message: String,
    },
    Outline {
        #[serde(default)]
        fallback: OutlineFallback,
    },
}

impl ActionSpec {
    /// Resolves budgets that the rule leaves unset from `output`.
    pub fn to_action(&self, output: &OutputConfig) -> Action {
        match self {
            Self::Pass => Action::Pass,
            Self::Trim {
                selection_budget_bytes,
                manifest_budget_bytes,
            } => Action::Trim {
                budget: Budget {
                    selection_bytes: selection_budget_bytes
                        .unwrap_or(output.selection_budget_bytes),
                    manifest_bytes: manifest_budget_bytes.unwrap_or(output.manifest_budget_bytes),
                },
            },
            Self::DenyRedirect { message } => Action::DenyRedirect {
                message: message.clone(),
            },
            Self::Outline { fallback } => Action::Outline {
                fallback: *fallback,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StorageConfig {
    /// Database location; unset means one database per project under the XDG
    /// data directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogConfig {
    pub level: String,
    /// Error log location; unset means the XDG state directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            level: "warn".to_owned(),
            path: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DaemonConfig {
    /// Hooks hand their work to the daemon, starting it when it is absent.
    pub enabled: bool,
    /// The daemon exits after this long without a request.
    pub idle_secs: u64,
    /// How long a hook waits for the daemon before doing the work itself.
    pub reply_timeout_ms: u64,
    /// Edited files whose parse trees the daemon keeps for incremental
    /// re-parsing, per language.
    pub retained_trees: usize,
}

const DEFAULT_DAEMON_IDLE_SECS: u64 = 900;
const DEFAULT_DAEMON_REPLY_TIMEOUT_MS: u64 = 1_000;
const DEFAULT_RETAINED_TREES: usize = 64;

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            idle_secs: DEFAULT_DAEMON_IDLE_SECS,
            reply_timeout_ms: DEFAULT_DAEMON_REPLY_TIMEOUT_MS,
            retained_trees: DEFAULT_RETAINED_TREES,
        }
    }
}

/// Limits on one call into a WASM plugin (design section 5.5.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WasmConfig {
    /// Fuel for one call; WebAssembly instructions consume about one unit
    /// each, and a call that runs out fails.
    pub fuel_per_call: u64,
    /// Largest linear memory a plugin instance may grow to.
    pub max_memory_bytes: u64,
}

/// About a second of WebAssembly on the reference machine, well past
/// any plugin call that fits a hook's deadline.
const DEFAULT_WASM_FUEL_PER_CALL: u64 = 1_000_000_000;
const DEFAULT_WASM_MAX_MEMORY_BYTES: u64 = 256 * 1024 * 1024;

impl Default for WasmConfig {
    fn default() -> Self {
        Self {
            fuel_per_call: DEFAULT_WASM_FUEL_PER_CALL,
            max_memory_bytes: DEFAULT_WASM_MAX_MEMORY_BYTES,
        }
    }
}

/// Process plugins (design section 5.5.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProcessConfig {
    /// Longest wait for a process plugin's answer to a call made for hook
    /// work or extraction; a plugin over it is killed and restarted later.
    pub call_timeout_ms: u64,
    /// Longest wait for an enricher's `enrich`, which may read a large
    /// graph.
    pub enrich_timeout_ms: u64,
    /// Wait before starting a failed plugin again; it doubles with each
    /// consecutive failure, up to a minute.
    pub restart_delay_ms: u64,
}

const DEFAULT_PROCESS_CALL_TIMEOUT_MS: u64 = 1_000;
const DEFAULT_PROCESS_ENRICH_TIMEOUT_MS: u64 = 120_000;
const DEFAULT_PROCESS_RESTART_DELAY_MS: u64 = 1_000;

impl Default for ProcessConfig {
    fn default() -> Self {
        Self {
            call_timeout_ms: DEFAULT_PROCESS_CALL_TIMEOUT_MS,
            enrich_timeout_ms: DEFAULT_PROCESS_ENRICH_TIMEOUT_MS,
            restart_delay_ms: DEFAULT_PROCESS_RESTART_DELAY_MS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpConfig {
    /// Longest tool answer; longer ones are cut with a note saying how to
    /// ask for the rest.
    pub max_output_bytes: usize,
}

/// Below Claude Code's 50,000-character limit, past which an MCP result is
/// saved to a file instead of shown.
const DEFAULT_MCP_MAX_OUTPUT_BYTES: usize = 40_000;

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            max_output_bytes: DEFAULT_MCP_MAX_OUTPUT_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GraphConfig {
    /// Extractors by name; files of other languages are not indexed.
    pub languages: Vec<String>,
    /// Larger files (generated or minified code) are not indexed.
    pub max_file_bytes: u64,
    /// Files whose lines are longer than this on average (minified code,
    /// embedded data) are not indexed; 0 means no limit.
    pub max_mean_line_bytes: u64,
    /// Globs of generated files, whose definitions are listed after
    /// hand-written ones; a glob without `/` matches the file name.
    pub generated_files: Vec<String>,
    /// Notices in a file's first lines that mark it generated: a phrase
    /// found anywhere in a line, or, with a leading `^`, one the line starts
    /// with after comment signs.
    pub generated_markers: Vec<String>,
    /// Start a background index when an agent session starts.
    pub index_on_session_start: bool,
    /// An index lock not updated for this long belongs to a crashed indexer.
    pub stale_lock_secs: u64,
    /// Tools whose successful call changed a file; the file is re-extracted
    /// after the call.
    pub update_tools: Vec<String>,
    /// Languages whose code calls each other; a reference resolves only to
    /// nodes of its own family. A language in no family is its own.
    pub language_families: Vec<Vec<String>>,
    /// Mention resolver by name, linking output lines to graph nodes.
    pub mention_resolver: String,
    /// Most definitions listed in a file outline.
    pub outline_max_entries: usize,
    /// Most output lines searched for mentions of code when trimming, from
    /// the most severe signals first.
    pub max_mention_lines: usize,
    /// Where a reference looks for definitions of its name, nearest first;
    /// the first scope holding any decides (design D13).
    pub reference_scopes: Vec<ReferenceScope>,
    /// More definitions than this in the deciding scope leave a reference
    /// ambiguous, without edges.
    pub max_reference_candidates: usize,
    /// Most functions a call through a field may hold for `graph path` to
    /// pass through it; other answers keep `max_reference_candidates`.
    pub max_path_fanout: usize,
    /// Method names that usually belong to a library type; called on a value
    /// of unknown type they are not linked to the project's definitions.
    /// `builtin` stands for the built-in list, which is spelled out only
    /// when the rules are needed: every hook loads the configuration.
    pub library_methods: BTreeSet<String>,
    /// Community detector by name, finding the parts of the project.
    pub community_detector: String,
    /// Enrichers by name, run after every index run (design 5.5.2).
    pub enrichers: Vec<String>,
}

impl GraphConfig {
    pub fn reference_rules(&self) -> ReferenceRules {
        ReferenceRules {
            scopes: self.reference_scopes.clone(),
            max_candidates: self.max_reference_candidates,
            library_methods: library_methods(self.library_methods.iter().map(String::as_str)),
        }
    }
}

const DEFAULT_GENERATED_FILES: [&str; 6] =
    ["moc_*", "ui_*.h", "qrc_*", "*.pb.*", "*_pb2.py", "*.g.*"];

const DEFAULT_GENERATED_MARKERS: [&str; 9] = [
    "DO NOT EDIT",
    "@generated",
    "^Generated by",
    "^Code generated",
    "^Auto-generated",
    "^Autogenerated",
    "^Automatically generated",
    "^This file was generated",
    "^This file is generated",
];

impl Default for GraphConfig {
    fn default() -> Self {
        Self {
            languages: [
                "c",
                "cpp",
                "python",
                "typescript",
                "tsx",
                "javascript",
                "rust",
            ]
            .map(str::to_owned)
            .to_vec(),
            max_file_bytes: DEFAULT_MAX_INDEXED_FILE_BYTES,
            max_mean_line_bytes: DEFAULT_MAX_MEAN_LINE_BYTES,
            generated_files: DEFAULT_GENERATED_FILES.map(str::to_owned).to_vec(),
            generated_markers: DEFAULT_GENERATED_MARKERS.map(str::to_owned).to_vec(),
            index_on_session_start: true,
            stale_lock_secs: DEFAULT_STALE_LOCK_SECS,
            update_tools: ["Edit", "Write", "MultiEdit", "NotebookEdit"]
                .map(str::to_owned)
                .to_vec(),
            mention_resolver: "default".to_owned(),
            outline_max_entries: DEFAULT_OUTLINE_MAX_ENTRIES,
            max_mention_lines: DEFAULT_MAX_MENTION_LINES,
            reference_scopes: DEFAULT_REFERENCE_SCOPES.to_vec(),
            max_reference_candidates: DEFAULT_MAX_REFERENCE_CANDIDATES,
            max_path_fanout: DEFAULT_MAX_PATH_FANOUT,
            library_methods: BTreeSet::from([BUILTIN_LIBRARY_METHODS.to_owned()]),
            community_detector: "louvain".to_owned(),
            enrichers: Vec::new(),
            language_families: vec![
                vec!["c".to_owned(), "cpp".to_owned()],
                vec![
                    "javascript".to_owned(),
                    "typescript".to_owned(),
                    "tsx".to_owned(),
                ],
            ],
        }
    }
}

/// The journal added to an agent's context after its conversation was
/// compacted (design 5.12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JournalConfig {
    pub enabled: bool,
    /// Session starts that get a journal, in the host's words.
    pub sources: Vec<String>,
    pub budget_bytes: usize,
    /// Journal by name.
    pub implementation: String,
    /// Ways to get the whole journal, named at its end; `{session}` in
    /// `call` is replaced by the session id.
    pub retrieval: Vec<RetrievalTemplate>,
}

impl Default for JournalConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            sources: vec!["compact".to_owned()],
            budget_bytes: DEFAULT_JOURNAL_BUDGET_BYTES,
            implementation: "default".to_owned(),
            retrieval: vec![RetrievalTemplate {
                label: "Whole journal".to_owned(),
                call: "ctxgraph journal {session}".to_owned(),
            }],
        }
    }
}

/// A plugin to load.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginSpec {
    pub name: String,
    /// Directory holding the plugin and its `plugin.toml`.
    pub path: PathBuf,
    /// Capabilities granted to the plugin; none by default.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    #[serde(default = "enabled")]
    pub enabled: bool,
    /// Passed to the plugin unchanged.
    #[serde(default, skip_serializing_if = "Table::is_empty")]
    pub options: Table,
}

fn enabled() -> bool {
    true
}

/// A classifier defined in configuration: lines matching `pattern` get one
/// signal. It runs only where it is listed in `output.classifiers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClassifierRule {
    pub name: String,
    /// Regular expression matched against each output line.
    pub pattern: String,
    /// Tool names; `*` matches any tool.
    #[serde(default = "any_tool")]
    pub tools: Vec<String>,
    /// Regular expression matched against the shell command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// A built-in kind (`error`, `warning`, `failure`, `panic`,
    /// `test-summary`, `summary`) or any other name for a custom kind.
    pub kind: String,
    pub severity: Severity,
    /// Runs only on outputs in which no other classifier recognized a line.
    #[serde(default)]
    pub fallback: bool,
}
