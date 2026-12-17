//! The four worlds as implementations of the engine's traits.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use ctxgraph_core::event::{Action, Budget, HookEvent, HookKind, OutlineFallback};
use ctxgraph_core::graph::{
    Confidence, Contribution, EdgeKind, Endpoint, EnrichEdge, EnrichNode, Enrichment, FileGraph,
    NodeId, NodeKind,
};
use ctxgraph_core::output::{LineRange, Selection, SelectionInput};
use ctxgraph_core::plugin::{
    ExtractedEdge, ExtractedGraph, ExtractedNode, ExtractedReference, ExtractedSpan,
    PluginConfidence, checked_score, checked_selection, checked_signals, file_graph,
};
use ctxgraph_core::signal::{ClassifyContext, LineSignal, Severity, Signal, SignalKind};
use ctxgraph_core::traits::{Enricher, Extractor, Policy, Selector, SignalClassifier};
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
mod enricher_world {
    wasmtime::component::bindgen!({ path: "../../wit", world: "enricher-plugin" });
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
host_import!(enricher_world);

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
        let found = found
            .into_iter()
            .map(|found| LineSignal {
                line: found.line,
                signal: Signal {
                    kind: SignalKind::from_name(&found.signal.kind),
                    severity: severity(found.signal.severity),
                },
            })
            .collect();
        checked_signals(&self.call.plugin, lines.len() as u64, found)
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
        let shown = ranges
            .into_iter()
            .map(|range| LineRange {
                first: range.first,
                last: range.last,
            })
            .collect();
        checked_selection(&self.call.plugin, input.lines.len() as u64, shown)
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
            WitAction::Outline => Action::Outline {
                fallback: OutlineFallback::default(),
            },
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
        file_graph(&self.call.plugin, path, source, &extracted_graph(extracted))
    }
}

/// An extractor plugin's answer in the shared form the host checks.
fn extracted_graph(
    wit: extractor_world::exports::ctxgraph::plugin::extractor::FileGraph,
) -> ExtractedGraph {
    use extractor_world::exports::ctxgraph::plugin::extractor::Confidence as WitConfidence;
    ExtractedGraph {
        nodes: wit
            .nodes
            .into_iter()
            .map(|node| ExtractedNode {
                key: node.key,
                parent: node.parent,
                kind: node.kind,
                name: node.name,
                qualified_name: node.qualified_name,
                span: ExtractedSpan {
                    start_byte: node.span.start_byte,
                    end_byte: node.span.end_byte,
                    start_line: node.span.start_line,
                    end_line: node.span.end_line,
                },
            })
            .collect(),
        edges: wit
            .edges
            .into_iter()
            .map(|edge| ExtractedEdge {
                from: edge.from,
                to: edge.to,
                kind: edge.kind,
                confidence: match edge.confidence {
                    WitConfidence::Extracted => PluginConfidence::Extracted,
                    WitConfidence::Inferred => PluginConfidence::Inferred,
                },
            })
            .collect(),
        references: wit
            .references
            .into_iter()
            .map(|r| ExtractedReference {
                from: r.from,
                name: r.name,
                kind: r.kind,
                line: r.line,
            })
            .collect(),
    }
}

pub(crate) struct WasmEnricher {
    runtime: Arc<Runtime>,
    call: CallContext,
    pre: enricher_world::EnricherPluginPre<State>,
    version: String,
}

impl WasmEnricher {
    pub(crate) fn new(
        runtime: Arc<Runtime>,
        call: CallContext,
        component: &Component,
        plugin_version: &str,
    ) -> Result<Self> {
        let pre = pre_instantiate!(
            enricher_world::EnricherPlugin::EnricherPluginPre,
            runtime,
            call,
            component
        );
        let mut store = call.store(&runtime.engine)?;
        let own_version = pre
            .instantiate(&mut store)
            .and_then(|plugin| plugin.ctxgraph_plugin_enricher().call_version(&mut store))
            .map_err(|err| call.error("version failed", &err))?;
        Ok(Self {
            runtime,
            // The plugin's own version too, so a rebuilt plugin contributes
            // again.
            version: format!("{plugin_version}+{own_version}"),
            call,
            pre,
        })
    }
}

impl Enricher for WasmEnricher {
    fn name(&self) -> &str {
        &self.call.plugin
    }

    fn version(&self) -> &str {
        &self.version
    }

    fn enrich(&self, project_root: &Path, previous_state: Option<&str>) -> Result<Enrichment> {
        use enricher_world::exports::ctxgraph::plugin::enricher::Enrichment as WitEnrichment;
        let mut store = self.call.store(&self.runtime.engine)?;
        let answer = self
            .pre
            .instantiate(&mut store)
            .and_then(|plugin| {
                plugin.ctxgraph_plugin_enricher().call_enrich(
                    &mut store,
                    &guest_path(project_root),
                    previous_state,
                )
            })
            .map_err(|err| self.call.error("enrich failed", &err))?
            .map_err(|message| Error::Plugin {
                name: self.call.plugin.clone(),
                message,
            })?;
        match answer {
            WitEnrichment::Unchanged => Ok(Enrichment::Unchanged),
            WitEnrichment::Contribution(contribution) => {
                to_contribution(&self.call.plugin, contribution).map(Enrichment::Contribution)
            }
        }
    }
}

/// An enricher plugin's contribution in the host's types; a score outside
/// 0..=1 is an error of the plugin.
fn to_contribution(
    plugin: &str,
    contribution: enricher_world::exports::ctxgraph::plugin::enricher::Contribution,
) -> Result<Contribution> {
    use enricher_world::exports::ctxgraph::plugin::enricher::{
        Confidence as WitConfidence, Endpoint as WitEndpoint,
    };
    let endpoint = |end: WitEndpoint| match end {
        WitEndpoint::Node(id) => Endpoint::Node(NodeId(id)),
        WitEndpoint::Own(key) => Endpoint::Own(key),
        WitEndpoint::At(at) => Endpoint::At {
            path: PathBuf::from(at.path),
            line: at.line,
        },
    };
    let nodes = contribution
        .nodes
        .into_iter()
        .map(|node| EnrichNode {
            key: node.key,
            kind: NodeKind::from_name(&node.kind),
            name: node.name,
            qualified_name: node.qualified_name,
            location: node
                .span
                .map(|span| (PathBuf::from(span.path), span.start_line, span.end_line)),
        })
        .collect();
    let mut edges = Vec::with_capacity(contribution.edges.len());
    for edge in contribution.edges {
        let score = edge
            .score
            .map(|value| checked_score(plugin, value))
            .transpose()?;
        edges.push(EnrichEdge {
            from: endpoint(edge.from),
            to: endpoint(edge.to),
            kind: EdgeKind::from_name(&edge.kind),
            confidence: match edge.confidence {
                WitConfidence::Extracted => Confidence::Extracted,
                WitConfidence::Inferred => Confidence::Inferred,
            },
            score,
        });
    }
    Ok(Contribution {
        state: contribution.state,
        nodes,
        edges,
    })
}
