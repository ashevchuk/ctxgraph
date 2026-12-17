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
    /// Whether a reference of this kind can point at a node of `target`'s
    /// kind: a call names something callable (a class is called to
    /// construct it), inheritance names a type. Plugin kinds are allowed.
    pub fn can_target(&self, target: &NodeKind) -> bool {
        match (self, target) {
            (_, NodeKind::File) => false,
            (Self::Calls, kind) => matches!(
                kind,
                NodeKind::Function | NodeKind::Method | NodeKind::Type | NodeKind::Custom(_)
            ),
            (Self::Inherits, kind) => matches!(kind, NodeKind::Type | NodeKind::Custom(_)),
            _ => true,
        }
    }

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

/// How sure a source is of an edge, from 0 to 1, kept in thousandths so
/// edges stay comparable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Score(u16);

impl Score {
    const SCALE: u16 = 1000;

    /// `None` for values outside 0..=1 or not finite.
    // The value is checked to lie in 0..=1, so the scaled one fits in u16
    // and is not negative.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn new(value: f64) -> Option<Self> {
        (value.is_finite() && (0.0..=1.0).contains(&value))
            .then(|| Self((value * f64::from(Self::SCALE)).round() as u16))
    }

    /// `None` above 1000.
    pub fn from_thousandths(thousandths: u16) -> Option<Self> {
        (thousandths <= Self::SCALE).then_some(Self(thousandths))
    }

    pub fn thousandths(self) -> u16 {
        self.0
    }

    pub fn value(self) -> f64 {
        f64::from(self.0) / f64::from(Self::SCALE)
    }
}

impl fmt::Display for Score {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.2}", self.value())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    pub from: NodeId,
    pub to: NodeId,
    pub kind: EdgeKind,
    pub confidence: Confidence,
    /// How sure the source of an inferred edge is, when it says.
    pub score: Option<Score>,
    /// The plugin that contributed the edge; `None` for built-in extractors.
    pub origin: Option<String>,
}

/// One end of an edge an enricher contributes (design 5.5.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// A node already in the graph.
    Node(NodeId),
    /// One of the enricher's own nodes, by key.
    Own(String),
    /// The innermost definition in `path` (relative to the project root)
    /// containing `line`, or the file node when none does.
    At { path: PathBuf, line: u64 },
}

/// A node of an enricher's own, such as a concept or a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrichNode {
    /// Unique within the contribution.
    pub key: String,
    pub kind: NodeKind,
    pub name: String,
    pub qualified_name: String,
    /// The file it belongs to and its lines, when it has them.
    pub location: Option<(PathBuf, u64, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrichEdge {
    pub from: Endpoint,
    pub to: Endpoint,
    pub kind: EdgeKind,
    pub confidence: Confidence,
    pub score: Option<Score>,
}

/// What an enricher contributes; replaces its previous contribution.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Contribution {
    /// Opaque to the host; passed back on the next run.
    pub state: String,
    pub nodes: Vec<EnrichNode>,
    pub edges: Vec<EnrichEdge>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Enrichment {
    /// The enricher's input has not changed since `previous_state`.
    Unchanged,
    Contribution(Contribution),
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

/// One file using definitions of another; `from` and `to` are indexes into
/// [`FileLinks::files`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FileLink {
    pub from: usize,
    pub to: usize,
    /// How much this use says about the two files belonging together.
    pub weight: f64,
}

/// The graph reduced to its source files.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FileLinks {
    /// Every source file, sorted.
    pub files: Vec<PathBuf>,
    /// At most one link per direction between two different files.
    pub links: Vec<FileLink>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Outgoing,
    Incoming,
    Both,
}

/// A reference to code found in tool output.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Mention {
    Location {
        path: PathBuf,
        line: u64,
        column: Option<u64>,
    },
    Symbol(String),
}

/// Where a reference looks for the definitions of its name (D13).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReferenceScope {
    /// The referring file.
    File,
    /// Files in the referring file's directory.
    Directory,
    /// Every file of the language family.
    Project,
}

/// How references resolve to definitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceRules {
    /// Scopes tried in order; the first holding any candidate decides.
    pub scopes: Vec<ReferenceScope>,
    /// More candidates than this in the deciding scope leaves the
    /// reference ambiguous.
    pub max_candidates: usize,
}

impl Default for ReferenceRules {
    fn default() -> Self {
        Self {
            scopes: vec![
                ReferenceScope::File,
                ReferenceScope::Directory,
                ReferenceScope::Project,
            ],
            max_candidates: 3,
        }
    }
}

/// What one reference resolves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution<'a> {
    /// No definition of the name in any scope.
    Unresolved,
    /// The definitions it links to.
    Targets(Vec<&'a Node>),
    /// Too many definitions in the nearest scope holding any.
    Ambiguous { candidates: usize },
}

/// A reference whose name has too many definitions to link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmbiguousReference {
    pub name: String,
    pub kind: EdgeKind,
    pub candidates: usize,
}

/// Resolves a reference of `kind` made in `from` (a project-relative path
/// with `/` separators, as stored) among `candidates`: the definitions of
/// its name in its language family. Candidates the kind cannot point at
/// ([`EdgeKind::can_target`]) are ignored.
pub fn resolve_reference<'a>(
    from: &std::path::Path,
    kind: &EdgeKind,
    candidates: &'a [Node],
    rules: &ReferenceRules,
) -> Resolution<'a> {
    let directory = from.parent();
    for scope in &rules.scopes {
        let in_scope: Vec<&Node> = candidates
            .iter()
            .filter(|node| kind.can_target(&node.kind))
            .filter(|node| match scope {
                ReferenceScope::File => node.path == from,
                ReferenceScope::Directory => node.path.parent() == directory,
                ReferenceScope::Project => true,
            })
            .collect();
        if in_scope.is_empty() {
            continue;
        }
        return if in_scope.len() > rules.max_candidates {
            Resolution::Ambiguous {
                candidates: in_scope.len(),
            }
        } else {
            Resolution::Targets(in_scope)
        };
    }
    Resolution::Unresolved
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(path: &str, name: &str) -> Node {
        Node {
            id: NodeId(format!("{path}#{name}")),
            kind: NodeKind::Function,
            name: name.to_owned(),
            qualified_name: name.to_owned(),
            path: PathBuf::from(path),
            span: Span {
                start_byte: 0,
                end_byte: 1,
                start_line: 1,
                end_line: 1,
            },
        }
    }

    fn ids(resolution: &Resolution<'_>) -> Vec<String> {
        match resolution {
            Resolution::Targets(nodes) => nodes.iter().map(|n| n.id.0.clone()).collect(),
            other => panic!("not targets: {other:?}"),
        }
    }

    #[test]
    fn the_nearest_scope_with_a_definition_decides() {
        let rules = ReferenceRules::default();
        let candidates = [def("a/x.rs", "f"), def("a/y.rs", "f"), def("b/z.rs", "f")];
        let from = |p: &str| {
            resolve_reference(
                std::path::Path::new(p),
                &EdgeKind::Calls,
                &candidates,
                &rules,
            )
        };
        assert_eq!(ids(&from("a/x.rs")), ["a/x.rs#f"]);
        assert_eq!(ids(&from("a/w.rs")), ["a/x.rs#f", "a/y.rs#f"]);
        assert_eq!(ids(&from("b/q.rs")), ["b/z.rs#f"]);
        assert_eq!(ids(&from("c/q.rs")).len(), 3);
        assert_eq!(
            resolve_reference(
                std::path::Path::new("a/x.rs"),
                &EdgeKind::Calls,
                &[],
                &rules
            ),
            Resolution::Unresolved
        );
    }

    #[test]
    fn too_many_candidates_in_the_deciding_scope_is_ambiguous() {
        let candidates: Vec<Node> = (0..5).map(|i| def(&format!("d{i}/m.rs"), "new")).collect();
        let rules = ReferenceRules::default();
        assert_eq!(
            resolve_reference(
                std::path::Path::new("x/main.rs"),
                &EdgeKind::Calls,
                &candidates,
                &rules
            ),
            Resolution::Ambiguous { candidates: 5 }
        );
        // A nearer scope with few candidates still links.
        assert_eq!(
            ids(&resolve_reference(
                std::path::Path::new("d3/n.rs"),
                &EdgeKind::Calls,
                &candidates,
                &rules
            )),
            ["d3/m.rs#new"]
        );
        let wide = ReferenceRules {
            max_candidates: 5,
            ..rules
        };
        assert_eq!(
            ids(&resolve_reference(
                std::path::Path::new("x/main.rs"),
                &EdgeKind::Calls,
                &candidates,
                &wide
            ))
            .len(),
            5
        );
    }

    #[test]
    fn a_reference_ignores_definitions_its_kind_cannot_name() {
        let mut module = def("a/x.rs", "map");
        module.kind = NodeKind::Module;
        let function = def("b/y.rs", "map");
        let rules = ReferenceRules::default();
        let candidates = [module, function];
        let from = std::path::Path::new("a/z.rs");
        // A call skips the module, even in the nearer directory.
        assert_eq!(
            ids(&resolve_reference(
                from,
                &EdgeKind::Calls,
                &candidates,
                &rules
            )),
            ["b/y.rs#map"]
        );
        assert_eq!(
            ids(&resolve_reference(
                from,
                &EdgeKind::Imports,
                &candidates,
                &rules
            )),
            ["a/x.rs#map"]
        );
        assert_eq!(
            resolve_reference(from, &EdgeKind::Inherits, &candidates, &rules),
            Resolution::Unresolved
        );
    }

    #[test]
    fn only_the_configured_scopes_are_tried() {
        let candidates = [def("a/x.rs", "f"), def("b/z.rs", "f")];
        let file_only = ReferenceRules {
            scopes: vec![ReferenceScope::File],
            max_candidates: 3,
        };
        assert_eq!(
            resolve_reference(
                std::path::Path::new("a/y.rs"),
                &EdgeKind::Calls,
                &candidates,
                &file_only
            ),
            Resolution::Unresolved
        );
        assert_eq!(
            ids(&resolve_reference(
                std::path::Path::new("a/x.rs"),
                &EdgeKind::Calls,
                &candidates,
                &file_only
            )),
            ["a/x.rs#f"]
        );
    }

    #[test]
    fn scores_keep_thousandths_and_reject_values_outside_zero_to_one() {
        assert_eq!(Score::new(0.8).map(Score::thousandths), Some(800));
        assert_eq!(Score::new(0.0).map(Score::thousandths), Some(0));
        assert_eq!(Score::new(1.0).map(Score::thousandths), Some(1000));
        for outside in [-0.01, 1.01, f64::NAN, f64::INFINITY] {
            assert_eq!(Score::new(outside), None, "{outside}");
        }
        assert_eq!(Score::from_thousandths(1001), None);
        assert_eq!(Score::from_thousandths(800), Score::new(0.8));
        assert_eq!(Score::new(0.8).unwrap().to_string(), "0.80");
    }
}
