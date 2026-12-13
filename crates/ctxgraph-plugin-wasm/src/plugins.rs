//! The four worlds as implementations of the engine's traits.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use ctxgraph_core::event::{Action, Budget, HookEvent, HookKind};
use ctxgraph_core::graph::{
    Confidence, Edge, EdgeKind, FileGraph, Node, NodeId, NodeKind, Reference, Span,
};
use ctxgraph_core::output::{LineRange, Selection, SelectionInput};
use ctxgraph_core::signal::{ClassifyContext, LineSignal, Severity, Signal, SignalKind};
use ctxgraph_core::traits::{Extractor, Policy, Selector, SignalClassifier};
use ctxgraph_core::{Error, Result};
use wasmtime::component::{Component, HasSelf};

use crate::grants::guest_path;
use crate::runtime::{CallContext, Runtime, State};

mod classifier_world {
    wasmtime::component::bindgen!({ path: "../../wit", world: "classifier-plugin" });
}
mod selector_world {
    wasmtime::component::bindgen!({ path: "../../wit", world: "selector-plugin" });
}
mod policy_world {
    wasmtime::component::bindgen!({ path: "../../wit", world: "policy-plugin" });
}
mod extractor_world {
    wasmtime::component::bindgen!({ path: "../../wit", world: "extractor-plugin" });
}

macro_rules! host_import {
    ($world:ident) => {
        impl $world::ctxgraph::plugin::host::Host for State {
            fn options(&mut self) -> String {
                self.options.to_string()
            }
        }
    };
}
// Worlds that use `types` get an (empty) host trait for it.
impl classifier_world::ctxgraph::plugin::types::Host for State {}
impl selector_world::ctxgraph::plugin::types::Host for State {}
host_import!(classifier_world);
host_import!(selector_world);
host_import!(policy_world);
host_import!(extractor_world);

/// Links `component` for one world: WASI plus the world's `host` import.
macro_rules! pre_instantiate {
    ($world:ident :: $bindings:ident :: $pre:ident, $runtime:expr, $call:expr, $component:expr) => {{
        let mut linker = $runtime.linker(&$call.plugin)?;
        $world::$bindings::add_to_linker::<State, HasSelf<State>>(&mut linker, |state| state)
            .map_err(|err| $call.error("cannot link the host interface", &err))?;
        let pre = linker
            .instantiate_pre($component)
            .map_err(|err| $call.error("does not fit its interface", &err))?;
        $world::$pre::new(pre).map_err(|err| $call.error("does not fit its interface", &err))?
    }};
}

fn severity(severity: classifier_world::ctxgraph::plugin::types::Severity) -> Severity {
    use classifier_world::ctxgraph::plugin::types::Severity as Wit;
    match severity {
        Wit::Info => Severity::Info,
        Wit::Warning => Severity::Warning,
        Wit::Error => Severity::Error,
        Wit::Fatal => Severity::Fatal,
    }
}

fn wit_severity(severity: Severity) -> selector_world::ctxgraph::plugin::types::Severity {
    use selector_world::ctxgraph::plugin::types::Severity as Wit;
    match severity {
        Severity::Info => Wit::Info,
        Severity::Warning => Wit::Warning,
        Severity::Error => Wit::Error,
        Severity::Fatal => Wit::Fatal,
    }
}

/// Classifier and selector traits cannot fail; a plugin failure there ends
/// the work with a panic naming the plugin, which the hook's and the
/// daemon's fail-open wrappers catch and log (design 5.5.1).
fn or_panic<T>(result: Result<T>) -> T {
    result.unwrap_or_else(|err| panic!("{err}"))
}

pub(crate) struct WasmClassifier {
    runtime: Arc<Runtime>,
    call: CallContext,
    pre: classifier_world::ClassifierPluginPre<State>,
    fallback: bool,
}

impl WasmClassifier {
    pub(crate) fn new(
        runtime: Arc<Runtime>,
        call: CallContext,
        component: &Component,
    ) -> Result<Self> {
        let pre = pre_instantiate!(
            classifier_world::ClassifierPlugin::ClassifierPluginPre,
            runtime,
            call,
            component
        );
        let mut store = call.store(&runtime.engine)?;
        let fallback = pre
            .instantiate(&mut store)
            .and_then(|plugin| {
                plugin
                    .ctxgraph_plugin_classifier()
                    .call_is_fallback(&mut store)
            })
            .map_err(|err| call.error("is-fallback failed", &err))?;
        Ok(Self {
            runtime,
            call,
            pre,
            fallback,
        })
    }

    fn try_classify(
        &self,
        context: &ClassifyContext<'_>,
        lines: &[&str],
    ) -> Result<Vec<LineSignal>> {
        use classifier_world::exports::ctxgraph::plugin::classifier::Context;
        let mut store = self.call.store(&self.runtime.engine)?;
        let owned: Vec<String> = lines.iter().map(|&l| l.to_owned()).collect();
        let found = self
            .pre
            .instantiate(&mut store)
            .and_then(|plugin| {
                plugin.ctxgraph_plugin_classifier().call_classify(
                    &mut store,
                    &Context {
                        tool_name: context.tool_name.to_owned(),
                        command: context.command.map(str::to_owned),
                    },
                    &owned,
                )
            })
            .map_err(|err| self.call.error("classify failed", &err))?;
        let total = lines.len() as u64;
        found
            .into_iter()
            .map(|found| {
                if !(1..=total).contains(&found.line) {
                    return Err(Error::Plugin {
                        name: self.call.plugin.clone(),
                        message: format!("classify returned line {} of {total}", found.line),
                    });
                }
                Ok(LineSignal {
                    line: found.line,
                    signal: Signal {
                        kind: SignalKind::from_name(&found.signal.kind),
                        severity: severity(found.signal.severity),
                    },
                })
            })
            .collect()
    }
}

impl SignalClassifier for WasmClassifier {
    fn name(&self) -> &str {
        &self.call.plugin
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

pub(crate) struct WasmSelector {
    runtime: Arc<Runtime>,
    call: CallContext,
    pre: selector_world::SelectorPluginPre<State>,
}

impl WasmSelector {
    pub(crate) fn new(
        runtime: Arc<Runtime>,
        call: CallContext,
        component: &Component,
    ) -> Result<Self> {
        let pre = pre_instantiate!(
            selector_world::SelectorPlugin::SelectorPluginPre,
            runtime,
            call,
            component
        );
        Ok(Self { runtime, call, pre })
    }

    fn try_select(&self, input: &SelectionInput<'_>) -> Result<Selection> {
        use selector_world::ctxgraph::plugin::types::{
            LineSignal as WitLineSignal, Signal as WitSignal,
        };
        use selector_world::exports::ctxgraph::plugin::selector::Input;
        let mut store = self.call.store(&self.runtime.engine)?;
        let wit_input = Input {
            lines: input.lines.iter().map(|&l| l.to_owned()).collect(),
            signals: input
                .signals
                .iter()
                .map(|s| WitLineSignal {
                    line: s.line,
                    signal: WitSignal {
                        kind: s.signal.kind.to_string(),
                        severity: wit_severity(s.signal.severity),
                    },
                })
                .collect(),
            budget_bytes: input.budget_bytes as u64,
            query: input.query.map(str::to_owned),
        };
        let ranges = self
            .pre
            .instantiate(&mut store)
            .and_then(|plugin| {
                plugin
                    .ctxgraph_plugin_selector()
                    .call_select(&mut store, &wit_input)
            })
            .map_err(|err| self.call.error("select failed", &err))?;
        let total = input.lines.len() as u64;
        let mut shown: Vec<LineRange> = Vec::with_capacity(ranges.len());
        for range in ranges {
            let previous_end = shown.last().map_or(0, |r| r.last);
            if range.first < 1
                || range.last < range.first
                || range.last > total
                || range.first <= previous_end
            {
                return Err(Error::Plugin {
                    name: self.call.plugin.clone(),
                    message: format!(
                        "select returned {}-{} for {total} lines; ranges must be sorted, non-overlapping and within the output",
                        range.first, range.last
                    ),
                });
            }
            shown.push(LineRange {
                first: range.first,
                last: range.last,
            });
        }
        Ok(Selection { shown })
    }
}

impl Selector for WasmSelector {
    fn name(&self) -> &str {
        &self.call.plugin
    }

    fn select(&self, input: &SelectionInput<'_>) -> Selection {
        or_panic(self.try_select(input))
    }
}

pub(crate) struct WasmPolicy {
    runtime: Arc<Runtime>,
    call: CallContext,
    pre: policy_world::PolicyPluginPre<State>,
}

impl WasmPolicy {
    pub(crate) fn new(
        runtime: Arc<Runtime>,
        call: CallContext,
        component: &Component,
    ) -> Result<Self> {
        let pre = pre_instantiate!(
            policy_world::PolicyPlugin::PolicyPluginPre,
            runtime,
            call,
            component
        );
        Ok(Self { runtime, call, pre })
    }
}

fn output_bytes(event: &HookEvent) -> Option<u64> {
    event.output.as_ref().map(|output| match &output.persisted {
        Some(persisted) => persisted.size_bytes.max(output.text.len() as u64),
        None => output.text.len() as u64,
    })
}

impl Policy for WasmPolicy {
    fn name(&self) -> &str {
        &self.call.plugin
    }

    fn evaluate(&self, event: &HookEvent) -> Result<Option<Action>> {
        use policy_world::exports::ctxgraph::plugin::policy::{
            Action as WitAction, Event, HookKind as WitKind,
        };
        let wit_event = Event {
            kind: match event.kind {
                HookKind::PreToolUse => WitKind::PreToolUse,
                HookKind::PostToolUse => WitKind::PostToolUse,
                HookKind::SessionStart => WitKind::SessionStart,
            },
            host: event.host.clone(),
            session_id: event.session_id.clone(),
            tool_name: event.tool_name.clone(),
            tool_input: event.tool_input.to_string(),
            output_bytes: output_bytes(event),
            cwd: guest_path(&event.cwd),
            project_root: event.project_root.as_deref().map(guest_path),
        };
        let mut store = self.call.store(&self.runtime.engine)?;
        let answer = self
            .pre
            .instantiate(&mut store)
            .and_then(|plugin| {
                plugin
                    .ctxgraph_plugin_policy()
                    .call_evaluate(&mut store, &wit_event)
            })
            .map_err(|err| self.call.error("evaluate failed", &err))?
            .map_err(|message| Error::Plugin {
                name: self.call.plugin.clone(),
                message,
            })?;
        let to_usize = |bytes: u64| usize::try_from(bytes).unwrap_or(usize::MAX);
        Ok(answer.map(|action| match action {
            WitAction::Pass => Action::Pass,
            WitAction::Trim(budget) => Action::Trim {
                budget: Budget {
                    selection_bytes: to_usize(budget.selection_bytes),
                    manifest_bytes: to_usize(budget.manifest_bytes),
                },
            },
            WitAction::DenyRedirect(message) => Action::DenyRedirect { message },
            WitAction::Outline => Action::Outline,
        }))
    }
}

/// Extension strings live as long as the process: the trait hands out
/// `&str`s, and each distinct one is kept once however often plugins load.
fn interned(text: &str) -> &'static str {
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

pub(crate) struct WasmExtractor {
    runtime: Arc<Runtime>,
    call: CallContext,
    pre: extractor_world::ExtractorPluginPre<State>,
    version: String,
    extensions: Vec<&'static str>,
}

impl WasmExtractor {
    pub(crate) fn new(
        runtime: Arc<Runtime>,
        call: CallContext,
        component: &Component,
        plugin_version: &str,
    ) -> Result<Self> {
        let pre = pre_instantiate!(
            extractor_world::ExtractorPlugin::ExtractorPluginPre,
            runtime,
            call,
            component
        );
        let mut store = call.store(&runtime.engine)?;
        let info = pre
            .instantiate(&mut store)
            .and_then(|plugin| plugin.ctxgraph_plugin_extractor().call_info(&mut store))
            .map_err(|err| call.error("info failed", &err))?;
        Ok(Self {
            runtime,
            // The plugin's own version too, so a rebuilt plugin re-extracts.
            version: format!("{plugin_version}+{}", info.version),
            extensions: info.extensions.iter().map(|e| interned(e)).collect(),
            call,
            pre,
        })
    }
}

impl Extractor for WasmExtractor {
    fn language(&self) -> &str {
        &self.call.plugin
    }

    fn version(&self) -> &str {
        &self.version
    }

    fn extensions(&self) -> &[&str] {
        &self.extensions
    }

    fn extract(&self, path: &Path, source: &[u8]) -> Result<FileGraph> {
        let mut store = self.call.store(&self.runtime.engine)?;
        let path_text = guest_path(path);
        let extracted = self
            .pre
            .instantiate(&mut store)
            .and_then(|plugin| {
                plugin
                    .ctxgraph_plugin_extractor()
                    .call_extract(&mut store, &path_text, source)
            })
            .map_err(|err| self.call.error("extract failed", &err))?
            .map_err(|message| Error::Plugin {
                name: self.call.plugin.clone(),
                message: format!("{path_text}: {message}"),
            })?;
        to_file_graph(&self.call.plugin, path, source, &extracted)
    }
}

/// The node for the whole file, as built-in extractors make it.
fn file_node(id: NodeId, path: &Path, source: &[u8]) -> Node {
    let lines = source.split_inclusive(|&b| b == b'\n').count() as u64;
    Node {
        id,
        kind: NodeKind::File,
        name: path
            .file_stem()
            .map_or_else(String::new, |s| s.to_string_lossy().into_owned()),
        qualified_name: path.to_string_lossy().into_owned(),
        path: path.to_path_buf(),
        span: Span {
            start_byte: 0,
            end_byte: source.len(),
            start_line: 1,
            end_line: lines.max(1),
        },
    }
}

/// Turns what an extractor plugin returned into nodes with ids, the file
/// node and containment edges, rejecting keys that clash or are unknown.
fn to_file_graph(
    plugin: &str,
    path: &Path,
    source: &[u8],
    extracted: &extractor_world::exports::ctxgraph::plugin::extractor::FileGraph,
) -> Result<FileGraph> {
    use extractor_world::exports::ctxgraph::plugin::extractor::Confidence as WitConfidence;
    let invalid = |message: String| Error::Plugin {
        name: plugin.to_owned(),
        message: format!("{}: {message}", path.display()),
    };
    let path_text = path.to_string_lossy();
    let file_id = NodeId(format!("{path_text}#"));
    let id_of = |key: &str| {
        if key.is_empty() {
            file_id.clone()
        } else {
            NodeId(format!("{path_text}#{key}"))
        }
    };
    let mut ids: HashMap<&str, NodeId> = HashMap::new();
    for node in &extracted.nodes {
        if node.key.is_empty() {
            return Err(invalid("a node has an empty key".to_owned()));
        }
        if ids.insert(&node.key, id_of(&node.key)).is_some() {
            return Err(invalid(format!("node key {:?} is used twice", node.key)));
        }
    }
    let known = |key: &str, what: &str| -> Result<NodeId> {
        if key.is_empty() {
            return Ok(file_id.clone());
        }
        ids.get(key)
            .cloned()
            .ok_or_else(|| invalid(format!("{what} names unknown node key {key:?}")))
    };
    let to_usize = |value: u64| usize::try_from(value).unwrap_or(usize::MAX);
    let mut graph = FileGraph::default();
    graph.nodes.push(file_node(file_id.clone(), path, source));
    for node in &extracted.nodes {
        let kind = NodeKind::from_name(&node.kind);
        if kind == NodeKind::File {
            return Err(invalid(format!(
                "node {:?} has kind file; the host adds the file node",
                node.key
            )));
        }
        let parent = match &node.parent {
            Some(parent) => known(parent, "a parent")?,
            None => file_id.clone(),
        };
        let id = ids[node.key.as_str()].clone();
        graph.nodes.push(Node {
            id: id.clone(),
            kind,
            name: node.name.clone(),
            qualified_name: node.qualified_name.clone(),
            path: path.to_path_buf(),
            span: Span {
                start_byte: to_usize(node.span.start_byte),
                end_byte: to_usize(node.span.end_byte),
                start_line: node.span.start_line,
                end_line: node.span.end_line,
            },
        });
        graph.edges.push(Edge {
            from: parent,
            to: id,
            kind: EdgeKind::Contains,
            confidence: Confidence::Extracted,
            origin: Some(plugin.to_owned()),
        });
    }
    for edge in &extracted.edges {
        graph.edges.push(Edge {
            from: known(&edge.from, "an edge")?,
            to: known(&edge.to, "an edge")?,
            kind: EdgeKind::from_name(&edge.kind),
            confidence: match edge.confidence {
                WitConfidence::Extracted => Confidence::Extracted,
                WitConfidence::Inferred => Confidence::Inferred,
            },
            origin: Some(plugin.to_owned()),
        });
    }
    for reference in &extracted.references {
        graph.references.push(Reference {
            from: known(&reference.from, "a reference")?,
            name: reference.name.clone(),
            kind: EdgeKind::from_name(&reference.kind),
            line: reference.line,
        });
    }
    Ok(graph)
}
