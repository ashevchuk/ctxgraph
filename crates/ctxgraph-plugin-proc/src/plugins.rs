//! The five interfaces over JSON-RPC: field names are the WIT ones in
//! `snake_case` (design 5.5.3).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ctxgraph_core::event::{Action, Budget, HookEvent, HookKind, OutlineFallback};
use ctxgraph_core::graph::{
    Contribution, EdgeKind, Endpoint, EnrichEdge, EnrichNode, Enrichment, FileGraph, NodeId,
    NodeKind,
};
use ctxgraph_core::output::{LineRange, Selection, SelectionInput};
use ctxgraph_core::plugin::{
    ExtractedGraph, PluginConfidence, checked_score, checked_selection, checked_signals, file_graph,
};
use ctxgraph_core::signal::{ClassifyContext, LineSignal, Severity, Signal, SignalKind};
use ctxgraph_core::traits::{Enricher, Extractor, Policy, Selector, SignalClassifier};
use ctxgraph_core::{Error, Result};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::process::ProcessPlugin;

/// Timeouts of a plugin's calls.
#[derive(Debug, Clone, Copy)]
pub struct Timeouts {
    pub call: Duration,
    pub enrich: Duration,
}

/// A process plugin and its timeouts, shared by every build of it.
#[derive(Debug, Clone)]
pub struct Remote {
    pub process: Arc<ProcessPlugin>,
    pub timeouts: Timeouts,
}

impl Remote {
    fn call<T: DeserializeOwned>(&self, method: &str, params: &Value) -> Result<T> {
        self.call_within(method, params, self.timeouts.call)
    }

    fn call_within<T: DeserializeOwned>(
        &self,
        method: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<T> {
        let result = self.process.call(method, params, timeout)?;
        serde_json::from_value(result).map_err(|err| Error::Plugin {
            name: self.process.name().to_owned(),
            message: format!("{method} answered in the wrong shape: {err}"),
        })
    }

    fn name(&self) -> &str {
        self.process.name()
    }
}

/// Classifier and selector traits cannot fail: a failure panics with the
/// plugin's name, which the fail-open wrappers catch and log (5.5.1).
fn or_panic<T>(result: Result<T>) -> T {
    result.unwrap_or_else(|err| panic!("{err}"))
}

fn severity_name(severity: Severity) -> &'static str {
    match severity {
        Severity::Info => "info",
        Severity::Warning => "warning",
        Severity::Error => "error",
        Severity::Fatal => "fatal",
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum WireSeverity {
    Info,
    Warning,
    Error,
    Fatal,
}

impl From<WireSeverity> for Severity {
    fn from(severity: WireSeverity) -> Self {
        match severity {
            WireSeverity::Info => Self::Info,
            WireSeverity::Warning => Self::Warning,
            WireSeverity::Error => Self::Error,
            WireSeverity::Fatal => Self::Fatal,
        }
    }
}

#[derive(Deserialize)]
struct WireSignal {
    kind: String,
    severity: WireSeverity,
}

#[derive(Deserialize)]
struct WireLineSignal {
    line: u64,
    signal: WireSignal,
}

pub struct ProcessClassifier {
    remote: Remote,
    fallback: bool,
}

impl ProcessClassifier {
    pub fn new(remote: Remote) -> Result<Self> {
        let fallback = remote.call("is_fallback", &json!({}))?;
        Ok(Self { remote, fallback })
    }

    fn try_classify(
        &self,
        context: &ClassifyContext<'_>,
        lines: &[&str],
    ) -> Result<Vec<LineSignal>> {
        let found: Vec<WireLineSignal> = self.remote.call(
            "classify",
            &json!({
                "context": {"tool_name": context.tool_name, "command": context.command},
                "lines": lines,
            }),
        )?;
        let found = found
            .into_iter()
            .map(|f| LineSignal {
                line: f.line,
                signal: Signal {
                    kind: SignalKind::from_name(&f.signal.kind),
                    severity: f.signal.severity.into(),
                },
            })
            .collect();
        checked_signals(self.remote.name(), lines.len() as u64, found)
    }
}

impl SignalClassifier for ProcessClassifier {
    fn name(&self) -> &str {
        self.remote.name()
    }

    fn classify(&self, context: &ClassifyContext<'_>, line: &str, signals: &mut Vec<Signal>) {
        let found = or_panic(self.try_classify(context, &[line]));
        signals.extend(found.into_iter().map(|s| s.signal));
    }

    fn classify_all(&self, context: &ClassifyContext<'_>, lines: &[&str]) -> Vec<LineSignal> {
        or_panic(self.try_classify(context, lines))
    }

    fn is_fallback(&self) -> bool {
        self.fallback
    }
}

#[derive(Deserialize)]
struct WireRange {
    first: u64,
    last: u64,
}

pub struct ProcessSelector {
    remote: Remote,
}

impl ProcessSelector {
    pub fn new(remote: Remote) -> Self {
        Self { remote }
    }

    fn try_select(&self, input: &SelectionInput<'_>) -> Result<Selection> {
        let signals: Vec<Value> = input
            .signals
            .iter()
            .map(|s| {
                json!({
                    "line": s.line,
                    "signal": {"kind": s.signal.kind.to_string(), "severity": severity_name(s.signal.severity)},
                })
            })
            .collect();
        let ranges: Vec<WireRange> = self.remote.call(
            "select",
            &json!({
                "lines": input.lines,
                "signals": signals,
                "budget_bytes": input.budget_bytes,
                "query": input.query,
            }),
        )?;
        let ranges = ranges
            .into_iter()
            .map(|r| LineRange {
                first: r.first,
                last: r.last,
            })
            .collect();
        checked_selection(self.remote.name(), input.lines.len() as u64, ranges)
    }
}

impl Selector for ProcessSelector {
    fn name(&self) -> &str {
        self.remote.name()
    }

    fn select(&self, input: &SelectionInput<'_>) -> Selection {
        or_panic(self.try_select(input))
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum WireAction {
    Pass,
    Trim {
        selection_bytes: u64,
        manifest_bytes: u64,
    },
    DenyRedirect {
        message: String,
    },
    Outline,
}

fn output_bytes(event: &HookEvent) -> Option<u64> {
    event.output.as_ref().map(|output| match &output.persisted {
        Some(persisted) => persisted.size_bytes.max(output.text.len() as u64),
        None => output.text.len() as u64,
    })
}

pub struct ProcessPolicy {
    remote: Remote,
}

impl ProcessPolicy {
    pub fn new(remote: Remote) -> Self {
        Self { remote }
    }
}

impl Policy for ProcessPolicy {
    fn name(&self) -> &str {
        self.remote.name()
    }

    fn evaluate(&self, event: &HookEvent) -> Result<Option<Action>> {
        let kind = match event.kind {
            HookKind::PreToolUse => "pre_tool_use",
            HookKind::PostToolUse => "post_tool_use",
            HookKind::SessionStart => "session_start",
        };
        let answer: Option<WireAction> = self.remote.call(
            "evaluate",
            &json!({"event": {
                "kind": kind,
                "host": event.host,
                "session_id": event.session_id,
                "tool_name": event.tool_name,
                "tool_input": event.tool_input,
                "output_bytes": output_bytes(event),
                "cwd": event.cwd.to_string_lossy(),
                "project_root": event.project_root.as_ref().map(|p| p.to_string_lossy()),
            }}),
        )?;
        let to_usize = |bytes: u64| usize::try_from(bytes).unwrap_or(usize::MAX);
        Ok(answer.map(|action| match action {
            WireAction::Pass => Action::Pass,
            WireAction::Trim {
                selection_bytes,
                manifest_bytes,
            } => Action::Trim {
                budget: Budget {
                    selection_bytes: to_usize(selection_bytes),
                    manifest_bytes: to_usize(manifest_bytes),
                },
            },
            WireAction::DenyRedirect { message } => Action::DenyRedirect { message },
            WireAction::Outline => Action::Outline {
                fallback: OutlineFallback::default(),
            },
        }))
    }
}

#[derive(Deserialize)]
struct WireInfo {
    version: String,
    extensions: Vec<String>,
}

pub struct ProcessExtractor {
    remote: Remote,
    version: String,
    extensions: Vec<&'static str>,
}

/// Extension strings live as long as the process, interned once each.
fn interned(text: &str) -> &'static str {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    static INTERNED: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    let mut set = INTERNED
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(&existing) = set.get(text) {
        return existing;
    }
    let leaked: &'static str = Box::leak(text.to_owned().into_boxed_str());
    set.insert(leaked);
    leaked
}

impl ProcessExtractor {
    pub fn new(remote: Remote, plugin_version: &str) -> Result<Self> {
        let info: WireInfo = remote.call("info", &json!({}))?;
        Ok(Self {
            // The plugin's own version too, so a changed plugin re-extracts.
            version: format!("{plugin_version}+{}", info.version),
            extensions: info.extensions.iter().map(|e| interned(e)).collect(),
            remote,
        })
    }
}

impl Extractor for ProcessExtractor {
    fn language(&self) -> &str {
        self.remote.name()
    }

    fn version(&self) -> &str {
        &self.version
    }

    fn extensions(&self) -> &[&str] {
        &self.extensions
    }

    fn extract(&self, path: &Path, source: &[u8]) -> Result<FileGraph> {
        let text = std::str::from_utf8(source).map_err(|_| Error::Plugin {
            name: self.remote.name().to_owned(),
            message: format!(
                "{}: not UTF-8, which a process extractor needs",
                path.display()
            ),
        })?;
        let extracted: ExtractedGraph = self.remote.call(
            "extract",
            &json!({"path": path.to_string_lossy(), "source": text}),
        )?;
        file_graph(self.remote.name(), path, source, &extracted)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireEndpoint {
    Node(String),
    Own(String),
    At { path: PathBuf, line: u64 },
}

impl From<WireEndpoint> for Endpoint {
    fn from(end: WireEndpoint) -> Self {
        match end {
            WireEndpoint::Node(id) => Self::Node(NodeId(id)),
            WireEndpoint::Own(key) => Self::Own(key),
            WireEndpoint::At { path, line } => Self::At { path, line },
        }
    }
}

#[derive(Deserialize)]
struct WireSpan {
    path: PathBuf,
    start_line: u64,
    end_line: u64,
}

#[derive(Deserialize)]
struct WireNode {
    key: String,
    kind: String,
    name: String,
    qualified_name: String,
    #[serde(default)]
    span: Option<WireSpan>,
}

#[derive(Deserialize)]
struct WireEdge {
    from: WireEndpoint,
    to: WireEndpoint,
    kind: String,
    confidence: PluginConfidence,
    #[serde(default)]
    score: Option<f64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WireEnrichment {
    Unchanged {
        unchanged: bool,
    },
    Contribution {
        state: String,
        #[serde(default)]
        nodes: Vec<WireNode>,
        #[serde(default)]
        edges: Vec<WireEdge>,
    },
}

pub struct ProcessEnricher {
    remote: Remote,
    version: String,
}

impl ProcessEnricher {
    pub fn new(remote: Remote, plugin_version: &str) -> Result<Self> {
        let own: String = remote.call("version", &json!({}))?;
        Ok(Self {
            version: format!("{plugin_version}+{own}"),
            remote,
        })
    }
}

impl Enricher for ProcessEnricher {
    fn name(&self) -> &str {
        self.remote.name()
    }

    fn version(&self) -> &str {
        &self.version
    }

    fn enrich(&self, project_root: &Path, previous_state: Option<&str>) -> Result<Enrichment> {
        let answer: WireEnrichment = self.remote.call_within(
            "enrich",
            &json!({"project_root": project_root.to_string_lossy(), "previous_state": previous_state}),
            self.remote.timeouts.enrich,
        )?;
        let (state, nodes, edges) = match answer {
            WireEnrichment::Unchanged { unchanged: true } => return Ok(Enrichment::Unchanged),
            WireEnrichment::Unchanged { unchanged: false } => {
                return Err(Error::Plugin {
                    name: self.name().to_owned(),
                    message: "enrich answered unchanged: false without a contribution".to_owned(),
                });
            }
            WireEnrichment::Contribution {
                state,
                nodes,
                edges,
            } => (state, nodes, edges),
        };
        let mut checked = Vec::with_capacity(edges.len());
        for edge in edges {
            checked.push(EnrichEdge {
                from: edge.from.into(),
                to: edge.to.into(),
                kind: EdgeKind::from_name(&edge.kind),
                confidence: edge.confidence.into(),
                score: edge
                    .score
                    .map(|value| checked_score(self.name(), value))
                    .transpose()?,
            });
        }
        Ok(Enrichment::Contribution(Contribution {
            state,
            nodes: nodes
                .into_iter()
                .map(|node| EnrichNode {
                    key: node.key,
                    kind: NodeKind::from_name(&node.kind),
                    name: node.name,
                    qualified_name: node.qualified_name,
                    location: node.span.map(|s| (s.path, s.start_line, s.end_line)),
                })
                .collect(),
            edges: checked,
        }))
    }
}
