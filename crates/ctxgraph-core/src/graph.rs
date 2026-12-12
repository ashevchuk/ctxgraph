//! Code graph: nodes and edges extracted from source files.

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

/// How an edge was established.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Confidence {
    /// Read directly from the syntax tree.
    Extracted,
    /// Resolved by name or heuristics; may be wrong.
    Inferred,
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
    pub path: PathBuf,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    pub from: NodeId,
    pub to: NodeId,
    pub kind: EdgeKind,
    pub confidence: Confidence,
}

/// Everything extracted from one file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileGraph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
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
