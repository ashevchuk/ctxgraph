//! What plugins return, and the checks every plugin host applies to it
//! (design 5.5.3), so a WASM and a process plugin are held to the same
//! rules.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::graph::{
    Confidence, Edge, EdgeKind, FileGraph, Node, NodeId, NodeKind, Receiver, Reference, Score, Span,
};
use crate::output::{LineRange, Selection};
use crate::signal::LineSignal;
use crate::{Error, Result};

/// The extension point a plugin implements; one per plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Interface {
    Classifier,
    Selector,
    Policy,
    Extractor,
    Enricher,
}

impl Interface {
    pub const ALL: [Self; 5] = [
        Self::Classifier,
        Self::Selector,
        Self::Policy,
        Self::Extractor,
        Self::Enricher,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Classifier => "classifier",
            Self::Selector => "selector",
            Self::Policy => "policy",
            Self::Extractor => "extractor",
            Self::Enricher => "enricher",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|i| i.name() == name)
    }
}

/// The WIT package version (and process protocol version) hosts implement.
pub const INTERFACE_VERSION: &str = "0.1.0";

fn plugin_error(plugin: &str, message: String) -> Error {
    Error::Plugin {
        name: plugin.to_owned(),
        message,
    }
}

/// Signals a classifier returned for an output of `total` lines; a line
/// number outside it is an error.
pub fn checked_signals(
    plugin: &str,
    total: u64,
    found: Vec<LineSignal>,
) -> Result<Vec<LineSignal>> {
    if let Some(bad) = found.iter().find(|s| !(1..=total).contains(&s.line)) {
        return Err(plugin_error(
            plugin,
            format!("classify returned line {} of {total}", bad.line),
        ));
    }
    Ok(found)
}

/// Ranges a selector returned for an output of `total` lines: sorted,
/// non-overlapping and within the output, or an error.
pub fn checked_selection(plugin: &str, total: u64, ranges: Vec<LineRange>) -> Result<Selection> {
    let mut previous_end = 0;
    for range in &ranges {
        if range.first < 1
            || range.last < range.first
            || range.last > total
            || range.first <= previous_end
        {
            return Err(plugin_error(
                plugin,
                format!(
                    "select returned {}-{} for {total} lines; ranges must be sorted, non-overlapping and within the output",
                    range.first, range.last
                ),
            ));
        }
        previous_end = range.last;
    }
    Ok(Selection { shown: ranges })
}

/// A score from 0 to 1, or an error.
pub fn checked_score(plugin: &str, value: f64) -> Result<Score> {
    Score::new(value)
        .ok_or_else(|| plugin_error(plugin, format!("edge score {value} is outside 0..=1")))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginConfidence {
    Extracted,
    Inferred,
}

impl From<PluginConfidence> for Confidence {
    fn from(confidence: PluginConfidence) -> Self {
        match confidence {
            PluginConfidence::Extracted => Self::Extracted,
            PluginConfidence::Inferred => Self::Inferred,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedSpan {
    pub start_byte: u64,
    pub end_byte: u64,
    pub start_line: u64,
    pub end_line: u64,
}

/// A definition an extractor plugin found; see the WIT `extractor` world.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedNode {
    pub key: String,
    #[serde(default)]
    pub parent: Option<String>,
    pub kind: String,
    pub name: String,
    pub qualified_name: String,
    pub span: ExtractedSpan,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedEdge {
    pub from: String,
    pub to: String,
    pub kind: String,
    pub confidence: PluginConfidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedReference {
    pub from: String,
    pub name: String,
    pub kind: String,
    pub line: u64,
}

/// What an extractor plugin returns for one file.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ExtractedGraph {
    #[serde(default)]
    pub nodes: Vec<ExtractedNode>,
    #[serde(default)]
    pub edges: Vec<ExtractedEdge>,
    #[serde(default)]
    pub references: Vec<ExtractedReference>,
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
pub fn file_graph(
    plugin: &str,
    path: &Path,
    source: &[u8],
    extracted: &ExtractedGraph,
) -> Result<FileGraph> {
    let invalid = |message: String| plugin_error(plugin, format!("{}: {message}", path.display()));
    let path_text = path.to_string_lossy();
    let file_id = NodeId(format!("{path_text}#"));
    let mut ids: HashMap<&str, NodeId> = HashMap::new();
    for node in &extracted.nodes {
        if node.key.is_empty() {
            return Err(invalid("a node has an empty key".to_owned()));
        }
        if ids
            .insert(&node.key, NodeId(format!("{path_text}#{}", node.key)))
            .is_some()
        {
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
            score: None,
            origin: Some(plugin.to_owned()),
        });
    }
    for edge in &extracted.edges {
        graph.edges.push(Edge {
            from: known(&edge.from, "an edge")?,
            to: known(&edge.to, "an edge")?,
            kind: EdgeKind::from_name(&edge.kind),
            confidence: edge.confidence.into(),
            score: None,
            origin: Some(plugin.to_owned()),
        });
    }
    for reference in &extracted.references {
        graph.references.push(Reference {
            from: known(&reference.from, "a reference")?,
            name: reference.name.clone(),
            kind: EdgeKind::from_name(&reference.kind),
            receiver: Receiver::None,
            qualifier: None,
            line: reference.line,
        });
    }
    Ok(graph)
}
