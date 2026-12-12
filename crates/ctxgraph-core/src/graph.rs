//! Code graph: nodes and edges extracted from source files.

use std::fmt;
use std::path::PathBuf;

/// Identifier of a graph node.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NodeKind {
    File,
    Module,
    Type,
    Function,
    Method,
    Constant,
    Variable,
    /// A kind contributed by a plugin.
    Custom(String),
}

impl NodeKind {
    /// Parses a kind name; names that are not built in become `Custom`.
    pub fn from_name(name: &str) -> Self {
        match name {
            "file" => Self::File,
            "module" => Self::Module,
            "type" => Self::Type,
            "function" => Self::Function,
            "method" => Self::Method,
            "constant" => Self::Constant,
            "variable" => Self::Variable,
            other => Self::Custom(other.to_owned()),
        }
    }
}

impl fmt::Display for NodeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::File => "file",
            Self::Module => "module",
            Self::Type => "type",
            Self::Function => "function",
            Self::Method => "method",
            Self::Constant => "constant",
            Self::Variable => "variable",
            Self::Custom(name) => name,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EdgeKind {
    Contains,
    Calls,
    Imports,
    References,
    Inherits,
    /// A kind contributed by a plugin.
    Custom(String),
}

impl EdgeKind {
    /// Parses a kind name; names that are not built in become `Custom`.
    pub fn from_name(name: &str) -> Self {
        match name {
            "contains" => Self::Contains,
            "calls" => Self::Calls,
            "imports" => Self::Imports,
            "references" => Self::References,
            "inherits" => Self::Inherits,
            other => Self::Custom(other.to_owned()),
        }
    }
}

impl fmt::Display for EdgeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Contains => "contains",
            Self::Calls => "calls",
            Self::Imports => "imports",
            Self::References => "references",
            Self::Inherits => "inherits",
            Self::Custom(name) => name,
        })
    }
}

/// How an edge was established.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Confidence {
    /// Read directly from the syntax tree.
    Extracted,
    /// Resolved by name or heuristics; may be wrong.
    Inferred,
}

impl Confidence {
    pub fn name(self) -> &'static str {
        match self {
            Self::Extracted => "extracted",
            Self::Inferred => "inferred",
        }
    }

    /// Parses a confidence name; anything unknown counts as inferred.
    pub fn from_name(name: &str) -> Self {
        if name == "extracted" {
            Self::Extracted
        } else {
            Self::Inferred
        }
    }
}

/// Location of a node in its file. Lines are 1-based and inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: u64,
    pub end_line: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub id: NodeId,
    pub kind: NodeKind,
    pub name: String,
    /// Name with its enclosing modules and types, e.g. `parser::Lexer::next`.
    pub qualified_name: String,
    pub path: PathBuf,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    pub from: NodeId,
    pub to: NodeId,
    pub kind: EdgeKind,
    pub confidence: Confidence,
    /// The plugin that contributed the edge; `None` for built-in extractors.
    pub origin: Option<String>,
}

/// A use of a name whose definition may be in another file, such as a call
/// or an import. Resolved against nodes by name when the graph is queried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    pub from: NodeId,
    pub name: String,
    pub kind: EdgeKind,
    pub line: u64,
}

/// Everything extracted from one file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileGraph {
    pub nodes: Vec<Node>,
    /// Edges between nodes of this file.
    pub edges: Vec<Edge>,
    pub references: Vec<Reference>,
}

/// What the graph knows about an indexed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRecord {
    pub path: PathBuf,
    /// Hash of the file's content when it was extracted.
    pub content_hash: String,
    pub language: String,
    /// Version of the extractor that produced the file's nodes; a change
    /// forces re-extraction.
    pub extractor_version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GraphStats {
    pub files: u64,
    pub nodes: u64,
    pub edges: u64,
    pub references: u64,
}

/// A summary of the whole graph.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GraphOverview {
    pub stats: GraphStats,
    /// Indexed files per language, most first.
    pub languages: Vec<(String, u64)>,
    /// Nodes per kind, most first (file nodes excluded).
    pub kinds: Vec<(NodeKind, u64)>,
    /// Files with the most nodes.
    pub largest_files: Vec<(PathBuf, u64)>,
    /// Nodes with the most incoming references and non-containment edges.
    pub most_referenced: Vec<(Node, u64)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Outgoing,
    Incoming,
    Both,
}

/// A reference to code found in tool output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mention {
    Location {
        path: PathBuf,
        line: u64,
        column: Option<u64>,
    },
    Symbol(String),
}
