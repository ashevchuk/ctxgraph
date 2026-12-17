//! Stored outputs, chunks, selections and manifests.

use std::ops::Range;
use std::path::PathBuf;

use crate::signal::SignalKind;

/// Identifier of a stored output.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SourceId(pub String);

/// Inclusive range of 1-based line numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LineRange {
    pub first: u64,
    pub last: u64,
}

impl LineRange {
    pub fn len(&self) -> u64 {
        self.last + 1 - self.first
    }

    pub fn is_empty(&self) -> bool {
        self.last < self.first
    }
}

/// A line-aligned piece of an output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub index: u32,
    pub lines: LineRange,
    pub bytes: Range<usize>,
}

/// Where an output came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceMeta {
    pub host: String,
    pub session_id: String,
    pub project_root: Option<PathBuf>,
    pub tool_name: String,
    pub tool_input: String,
    pub created_unix_ms: i64,
}

/// What the store knows about an output besides its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredOutput {
    pub id: SourceId,
    pub meta: SourceMeta,
    pub total_lines: u64,
    pub total_bytes: u64,
}

/// An output to store.
#[derive(Debug, Clone)]
pub struct NewSource<'a> {
    pub meta: SourceMeta,
    pub text: &'a str,
    pub chunks: &'a [Chunk],
    pub signals: &'a [crate::signal::LineSignal],
}

/// Which full-text index a search uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchMode {
    /// Word matches first, then substring matches to fill the limit.
    #[default]
    Auto,
    /// Stemmed word matches; every word must occur.
    Words,
    /// Substring matches, for paths and identifiers.
    Substring,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuery {
    pub text: String,
    pub mode: SearchMode,
    pub source: Option<SourceId>,
    pub session_id: Option<String>,
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub source: SourceId,
    pub lines: LineRange,
    pub snippet: String,
    pub score: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StoreStats {
    pub sources: u64,
    pub chunks: u64,
    pub stored_bytes: u64,
}

/// What to delete from the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PurgeScope {
    Source(SourceId),
    Session(String),
    Project(PathBuf),
    All,
}

/// Input to a [`crate::traits::Selector`].
#[derive(Debug, Clone, Copy)]
pub struct SelectionInput<'a> {
    pub lines: &'a [&'a str],
    pub signals: &'a [crate::signal::LineSignal],
    pub budget_bytes: usize,
    /// Text derived from the tool call; lines matching it are preferred.
    pub query: Option<&'a str>,
}

/// Lines chosen to be shown, as sorted, non-overlapping ranges.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Selection {
    pub shown: Vec<LineRange>,
}

/// Everything a manifest must report (design section 6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub source: SourceId,
    pub retrieval: Vec<RetrievalHint>,
    pub total_lines: u64,
    pub total_bytes: u64,
    pub shown_lines: u64,
    pub shown_bytes: u64,
    pub hidden_signals: Vec<HiddenSignals>,
    pub exit_summary: Option<String>,
    pub graph_links: Vec<GraphLink>,
}

/// One way to fetch the hidden content, e.g. a CLI command or an MCP call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetrievalHint {
    pub label: String,
    pub call: String,
}

/// Hidden lines of one signal kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HiddenSignals {
    pub kind: SignalKind,
    pub count: u64,
    pub first_line: u64,
    pub last_line: u64,
    pub first_text: Option<String>,
}

/// A graph node mentioned in a hidden signal line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphLink {
    pub node: crate::graph::NodeId,
    pub name: String,
    pub path: PathBuf,
    pub line: u64,
}
