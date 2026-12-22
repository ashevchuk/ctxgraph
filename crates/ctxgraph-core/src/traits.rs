//! Extension points. Each trait has a registry in the engine; configuration
//! selects and orders implementations by name.

use std::path::{Path, PathBuf};

use crate::Result;
use crate::config::PluginSpec;
use crate::event::{Action, Decision, HookEvent, HookKind};
use crate::graph::{
    AmbiguousReference, Direction, Edge, EdgeKind, Enrichment, FileGraph, FileLinks, FileRecord,
    GraphOverview, GraphStats, Mention, Node, NodeId, UnlinkedReference,
};
use crate::journal::{JournalInput, SessionLog};
use crate::output::{
    Chunk, LineRange, Manifest, NewSource, PurgeScope, SearchHit, SearchQuery, Selection,
    SelectionInput, SourceId, SourceMeta, StoreStats, StoredOutput,
};
use crate::signal::{ClassifyContext, LineSignal, Signal};

/// Translates between a host's hook wire format and canonical events.
pub trait Host: Send + Sync {
    fn name(&self) -> &str;

    fn decode(&self, kind: HookKind, payload: &[u8]) -> Result<HookEvent>;

    /// Returns the bytes to print, or `None` when the host expects no output.
    fn encode(&self, event: &HookEvent, decision: &Decision) -> Result<Option<String>>;

    /// The complete tool output. Hosts that save large outputs to files
    /// override this to read them from the locations they trust; the default
    /// refuses persisted outputs because it cannot check their path.
    fn read_full_output(&self, event: &HookEvent) -> Result<Option<String>> {
        match &event.output {
            None => Ok(None),
            Some(output) if output.persisted.is_none() => Ok(Some(output.text.clone())),
            Some(_) => Err(crate::Error::Decode {
                host: self.name().to_owned(),
                message: "host cannot read persisted output".to_owned(),
            }),
        }
    }

    /// What the agent did in the event's session so far; `None` when the
    /// host keeps no record.
    fn session_log(&self, event: &HookEvent) -> Result<Option<SessionLog>> {
        let _ = event;
        Ok(None)
    }

    /// [`Self::session_log`] of any session; `None` when there is no record
    /// of it.
    fn find_session_log(&self, session_id: &str) -> Result<Option<SessionLog>> {
        let _ = session_id;
        Ok(None)
    }
}

/// Storage of full tool outputs.
pub trait OutputStore: Send {
    fn put(&self, source: &NewSource<'_>) -> Result<SourceId>;

    fn meta(&self, source: &SourceId) -> Result<Option<SourceMeta>>;

    /// Outputs stored from one agent session, newest first.
    fn session_outputs(&self, session_id: &str) -> Result<Vec<StoredOutput>>;

    fn search(&self, query: &SearchQuery) -> Result<Vec<SearchHit>>;

    /// Lines of a stored output; the range is clamped to the output's length.
    fn lines(&self, source: &SourceId, range: LineRange) -> Result<Vec<String>>;

    fn stats(&self) -> Result<StoreStats>;

    /// Returns the number of sources removed.
    fn purge(&self, scope: &PurgeScope) -> Result<u64>;
}

/// Storage of the code graph.
pub trait GraphStore: Send {
    /// Replaces everything previously extracted from `file.path`.
    fn replace_file(&self, file: &FileRecord, graph: &FileGraph) -> Result<()>;

    fn remove_file(&self, path: &Path) -> Result<()>;

    fn file(&self, path: &Path) -> Result<Option<FileRecord>>;

    fn file_paths(&self) -> Result<Vec<PathBuf>>;

    fn node(&self, id: &NodeId) -> Result<Option<Node>>;

    /// Nodes whose name or qualified name equals `name`, file nodes last.
    fn find_by_name(&self, name: &str, limit: usize) -> Result<Vec<Node>>;

    /// Nodes of one file in source order.
    fn nodes_in_file(&self, path: &Path) -> Result<Vec<Node>>;

    /// Adjacent nodes; references are resolved as inferred edges by
    /// [`crate::graph::resolve_reference`]. An empty `kinds` means every
    /// kind.
    fn neighbors(
        &self,
        id: &NodeId,
        direction: Direction,
        kinds: &[EdgeKind],
    ) -> Result<Vec<(Edge, Node)>>;

    /// References made by `id` that have too many candidate definitions to
    /// become edges.
    fn ambiguous_references(&self, id: &NodeId) -> Result<Vec<AmbiguousReference>>;

    /// References made by `id` that link to nothing, with the reason. Costs
    /// more than [`Self::ambiguous_references`]: it works out the type of
    /// what each call is made on.
    fn unlinked_references(&self, id: &NodeId) -> Result<Vec<UnlinkedReference>>;

    /// Calls made by `id` through a field that holds more functions than a
    /// reference may link to, as edges to every function stored when they
    /// are at most `max`; path searches pass through them (design 5.16).
    /// A store without fields has none.
    fn fanout_neighbors(&self, id: &NodeId, max: usize) -> Result<Vec<(Edge, Node)>> {
        let _ = (id, max);
        Ok(Vec::new())
    }

    fn stats(&self) -> Result<GraphStats>;

    /// A summary with at most `limit` entries per list.
    fn overview(&self, limit: usize) -> Result<GraphOverview>;

    /// Which source files use which. A resolved reference weighs one over
    /// its number of targets, divided by the square root of how often other
    /// files use the target; an edge between files weighs one.
    fn file_links(&self) -> Result<FileLinks>;

    /// The innermost definition in `path` containing `line`, else the file
    /// node; `None` when the file is not in the graph.
    fn node_at(&self, path: &Path, line: u64) -> Result<Option<NodeId>>;

    /// Version and state of an enricher's stored contribution.
    fn enrichment(&self, enricher: &str) -> Result<Option<(String, String)>>;

    /// Names of the enrichers with a stored contribution.
    fn enrichments(&self) -> Result<Vec<String>>;

    /// Replaces an enricher's contribution: `graph` holds its own nodes
    /// (with their files in `Node::path`, or none) and its edges, all with
    /// final node ids.
    fn replace_enrichment(
        &self,
        enricher: &str,
        version: &str,
        state: &str,
        graph: &FileGraph,
    ) -> Result<()>;

    fn remove_enrichment(&self, enricher: &str) -> Result<()>;
}

/// Groups files that use each other more than the rest.
pub trait CommunityDetector: Send + Sync {
    fn name(&self) -> &str;

    /// Groups of indexes into `links.files`, each file in exactly one group.
    /// The order of `links.links` makes no difference.
    fn detect(&self, links: &FileLinks) -> Vec<Vec<usize>>;
}

/// Splits text into line-aligned chunks with stable line numbers.
pub trait Chunker: Send + Sync {
    fn name(&self) -> &str;

    fn chunk(&self, text: &str) -> Vec<Chunk>;
}

/// Recognizes signal lines. Several classifiers run on each line.
pub trait SignalClassifier: Send + Sync {
    fn name(&self) -> &str;

    fn classify(&self, context: &ClassifyContext<'_>, line: &str, signals: &mut Vec<Signal>);

    /// Signals of all `lines` of one output, numbered from 1, in any order.
    /// Implementations whose per-call cost is high (plugins) classify the
    /// whole output in one call; the default classifies line by line.
    fn classify_all(&self, context: &ClassifyContext<'_>, lines: &[&str]) -> Vec<LineSignal> {
        let mut out = Vec::new();
        let mut found = Vec::new();
        for (number, line) in (1u64..).zip(lines) {
            self.classify(context, line, &mut found);
            out.extend(found.drain(..).map(|signal| LineSignal {
                line: number,
                signal,
            }));
        }
        out
    }

    /// A fallback classifier runs only on outputs in which no other
    /// classifier recognized any line.
    fn is_fallback(&self) -> bool {
        false
    }
}

/// A shared classifier is a classifier, so a registry can hand out one
/// loaded plugin many times.
impl<T: SignalClassifier + ?Sized> SignalClassifier for std::sync::Arc<T> {
    fn name(&self) -> &str {
        (**self).name()
    }

    fn classify(&self, context: &ClassifyContext<'_>, line: &str, signals: &mut Vec<Signal>) {
        (**self).classify(context, line, signals);
    }

    fn classify_all(&self, context: &ClassifyContext<'_>, lines: &[&str]) -> Vec<LineSignal> {
        (**self).classify_all(context, lines)
    }

    fn is_fallback(&self) -> bool {
        (**self).is_fallback()
    }
}

/// Chooses which lines to show within a byte budget.
pub trait Selector: Send + Sync {
    fn name(&self) -> &str;

    fn select(&self, input: &SelectionInput<'_>) -> Selection;
}

impl<T: Selector + ?Sized> Selector for std::sync::Arc<T> {
    fn name(&self) -> &str {
        (**self).name()
    }

    fn select(&self, input: &SelectionInput<'_>) -> Selection {
        (**self).select(input)
    }
}

/// Renders the manifest of hidden content.
pub trait ManifestRenderer: Send + Sync {
    fn name(&self) -> &str;

    /// Renders within `budget_bytes`. When the budget is too small, texts are
    /// dropped before counts.
    fn render(&self, manifest: &Manifest, budget_bytes: usize) -> String;
}

/// Writes the journal of a session.
pub trait Journal: Send + Sync {
    fn name(&self) -> &str;

    /// At most `budget_bytes` of text that says what it leaves out; empty
    /// when there is nothing to tell.
    fn write(&self, input: &JournalInput<'_>, budget_bytes: usize) -> String;
}

/// Decides what to do with an event.
pub trait Policy: Send + Sync {
    fn name(&self) -> &str;

    /// Does setup that is otherwise put off until a call needs it, and
    /// reports errors in it.
    fn prepare(&self) -> Result<()> {
        Ok(())
    }

    /// `None` means no opinion; the next policy is asked.
    fn evaluate(&self, event: &HookEvent) -> Result<Option<Action>>;
}

impl<T: Policy + ?Sized> Policy for std::sync::Arc<T> {
    fn name(&self) -> &str {
        (**self).name()
    }

    fn prepare(&self) -> Result<()> {
        (**self).prepare()
    }

    fn evaluate(&self, event: &HookEvent) -> Result<Option<Action>> {
        (**self).evaluate(event)
    }
}

/// Turns one source file into graph nodes and edges.
pub trait Extractor: Send + Sync {
    fn language(&self) -> &str;

    /// Changes whenever the extractor would produce different output, so
    /// files extracted by an older version are re-extracted.
    fn version(&self) -> &str;

    fn extensions(&self) -> &[&str];

    /// Whether `source` is certainly this extractor's language. Decides
    /// between extractors that claim the same extension; when none
    /// recognizes the content, the first one listed takes the file.
    fn recognizes(&self, source: &[u8]) -> bool {
        let _ = source;
        false
    }

    /// Whether `source` is certainly not this extractor's language, so the
    /// file stays out of the graph unless another extractor claims it.
    fn rejects(&self, source: &[u8]) -> bool {
        let _ = source;
        false
    }

    fn extract(&self, path: &Path, source: &[u8]) -> Result<FileGraph>;

    /// Does expensive setup now (such as compiling a query) and reports
    /// errors in it; otherwise it happens on the first extraction.
    fn prepare(&self) -> Result<()> {
        Ok(())
    }

    /// Keeps what the last `files` extractions parsed, so that extracting an
    /// edited version of one of those files can reuse it. Only worth it in
    /// a long-lived process; ignored by extractors that cannot reuse work.
    fn retain_trees(&self, files: usize) {
        let _ = files;
    }
}

/// A shared extractor is an extractor, so one compiled set can serve many
/// indexers.
impl<T: Extractor + ?Sized> Extractor for std::sync::Arc<T> {
    fn language(&self) -> &str {
        (**self).language()
    }

    fn version(&self) -> &str {
        (**self).version()
    }

    fn extensions(&self) -> &[&str] {
        (**self).extensions()
    }

    fn recognizes(&self, source: &[u8]) -> bool {
        (**self).recognizes(source)
    }

    fn rejects(&self, source: &[u8]) -> bool {
        (**self).rejects(source)
    }

    fn extract(&self, path: &Path, source: &[u8]) -> Result<FileGraph> {
        (**self).extract(path, source)
    }

    fn prepare(&self) -> Result<()> {
        (**self).prepare()
    }

    fn retain_trees(&self, files: usize) {
        (**self).retain_trees(files);
    }
}

/// Finds references to code in output lines and resolves them to nodes.
pub trait MentionResolver: Send + Sync {
    fn name(&self) -> &str;

    fn find_mentions(&self, line: &str) -> Vec<Mention>;

    /// `project_root` lets absolute paths in output match the graph's
    /// root-relative ones.
    fn resolve(
        &self,
        mention: &Mention,
        graph: &dyn GraphStore,
        project_root: &Path,
    ) -> Result<Option<NodeId>>;
}

/// Adds what no single file shows to an indexed project's graph (design
/// 5.5.2).
pub trait Enricher: Send + Sync {
    fn name(&self) -> &str;

    /// Changes when the enricher would contribute differently from the same
    /// input; a stored contribution of another version is replaced.
    fn version(&self) -> &str;

    /// `previous_state` is the state of the stored contribution of this
    /// version, if any.
    fn enrich(&self, project_root: &Path, previous_state: Option<&str>) -> Result<Enrichment>;
}

impl<T: Enricher + ?Sized> Enricher for std::sync::Arc<T> {
    fn name(&self) -> &str {
        (**self).name()
    }

    fn version(&self) -> &str {
        (**self).version()
    }

    fn enrich(&self, project_root: &Path, previous_state: Option<&str>) -> Result<Enrichment> {
        (**self).enrich(project_root, previous_state)
    }
}

/// Implementations a plugin contributes.
#[derive(Default)]
pub struct LoadedPlugin {
    pub classifiers: Vec<Box<dyn SignalClassifier>>,
    pub extractors: Vec<Box<dyn Extractor>>,
    pub selectors: Vec<Box<dyn Selector>>,
    pub policies: Vec<Box<dyn Policy>>,
    pub enrichers: Vec<Box<dyn Enricher>>,
}

impl std::fmt::Debug for LoadedPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedPlugin")
            .field("classifiers", &self.classifiers.len())
            .field("extractors", &self.extractors.len())
            .field("selectors", &self.selectors.len())
            .field("policies", &self.policies.len())
            .field("enrichers", &self.enrichers.len())
            .finish()
    }
}

/// Loads plugins of one kind (WASM or process).
pub trait PluginHost: Send + Sync {
    /// The plugin kind this host loads, as written in `plugin.toml`.
    fn kind(&self) -> &str;

    fn load(&self, spec: &PluginSpec) -> Result<LoadedPlugin>;
}
