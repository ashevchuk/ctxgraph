//! Code graph: nodes and edges extracted from source files.

use std::collections::BTreeSet;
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
    /// construct it), inheritance names a type, and no method is named without
    /// calling it. Plugin kinds are allowed.
    pub fn can_target(&self, target: &NodeKind) -> bool {
        match (self, target) {
            (kind, NodeKind::File) => *kind == Self::Imports,
            (Self::Calls, kind) => matches!(
                kind,
                NodeKind::Function | NodeKind::Method | NodeKind::Type | NodeKind::Custom(_)
            ),
            (Self::Inherits, kind) => matches!(kind, NodeKind::Type | NodeKind::Custom(_)),
            (Self::References, kind) => *kind != NodeKind::Method,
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

/// What a call is made on, as far as the call itself shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, PartialOrd, Ord, Hash)]
pub enum Receiver {
    /// Not known, or a qualifier (`Parser::new()`).
    #[default]
    None,
    /// Nothing, in a language where a name alone never means a method.
    Name,
    /// Nothing, in a language where a name alone can also mean a member of
    /// the enclosing class (C++).
    NameOrMember,
    /// The object whose method makes the call (`self.parse()`).
    Enclosing,
    /// Nothing: the path of a file, given as the qualifier.
    File,
    /// A value of unknown type, in a language where only methods are called
    /// this way (`tokens.len()` in Rust).
    Value,
    /// A value or a module, whose functions are called the same way
    /// (`os.getcwd()` in Python).
    ValueOrModule,
    /// Nothing: a macro is expanded (`matches!(a, b)` in Rust), which can
    /// only name a macro.
    Macro,
}

/// Kind of the nodes that macro definitions become.
const MACRO_KIND: &str = "macro";

impl Receiver {
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Name => "name",
            Self::NameOrMember => "name_or_member",
            Self::Enclosing => "enclosing",
            Self::File => "file",
            Self::Value => "value",
            Self::ValueOrModule => "value_or_module",
            Self::Macro => "macro",
        }
    }

    /// The inverse of [`Receiver::name`]; unknown names mean `None`.
    pub fn from_name(name: &str) -> Self {
        match name {
            "name" => Self::Name,
            "name_or_member" => Self::NameOrMember,
            "enclosing" => Self::Enclosing,
            "file" => Self::File,
            "value" => Self::Value,
            "value_or_module" => Self::ValueOrModule,
            "macro" => Self::Macro,
            _ => Self::None,
        }
    }

    fn can_reach(self, target: &NodeKind) -> bool {
        if (self == Self::File) != (*target == NodeKind::File) {
            return false;
        }
        match self {
            Self::File
            | Self::None
            | Self::NameOrMember
            | Self::Enclosing
            | Self::ValueOrModule => true,
            Self::Name => *target != NodeKind::Method,
            Self::Value => matches!(target, NodeKind::Method | NodeKind::Custom(_)),
            Self::Macro => matches!(target, NodeKind::Custom(kind) if kind == MACRO_KIND),
        }
    }
}

/// A use of a name whose definition may be in another file, such as a call
/// or an import. Resolved against nodes by name when the graph is queried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    pub from: NodeId,
    pub name: String,
    pub kind: EdgeKind,
    pub receiver: Receiver,
    /// What stands before the name in a qualified one: `index` in
    /// `app::index::Database`.
    pub qualifier: Option<String>,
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
    /// Method names that usually belong to a library type (`len`, `get`):
    /// called on a value of unknown type they are never linked.
    pub library_methods: BTreeSet<String>,
}

/// Methods of the standard collections, strings, iterators and files of the
/// built-in languages, and of the DOM.
pub const LIBRARY_METHODS: &[&str] = &[
    "len",
    "size",
    "length",
    "count",
    "capacity",
    "empty",
    "is_empty",
    "isEmpty",
    "begin",
    "end",
    "cbegin",
    "cend",
    "rbegin",
    "rend",
    "front",
    "back",
    "first",
    "last",
    "at",
    "push",
    "pop",
    "push_back",
    "pop_back",
    "push_front",
    "pop_front",
    "emplace",
    "emplace_back",
    "insert",
    "append",
    "extend",
    "add",
    "remove",
    "erase",
    "delete",
    "clear",
    "reserve",
    "resize",
    "get",
    "get_mut",
    "set",
    "has",
    "contains",
    "contains_key",
    "includes",
    "find",
    "index",
    "indexOf",
    "entry",
    "keys",
    "values",
    "items",
    "iter",
    "iter_mut",
    "into_iter",
    "next",
    "map",
    "filter",
    "reduce",
    "fold",
    "forEach",
    "for_each",
    "some",
    "every",
    "any",
    "all",
    "collect",
    "join",
    "split",
    "slice",
    "splice",
    "concat",
    "replace",
    "trim",
    "strip",
    "substr",
    "substring",
    "lower",
    "upper",
    "toString",
    "to_string",
    "toLowerCase",
    "toUpperCase",
    "c_str",
    "data",
    "startsWith",
    "endsWith",
    "starts_with",
    "ends_with",
    "startswith",
    "endswith",
    "sort",
    "reverse",
    "copy",
    "clone",
    "swap",
    "match",
    "test",
    "exec",
    "then",
    "catch",
    "finally",
    "unwrap",
    "expect",
    "ok",
    "err",
    "as_ref",
    "as_mut",
    "as_str",
    "as_bytes",
    "lock",
    "unlock",
    "path",
    "exists",
    "open",
    "close",
    "read",
    "write",
    "flush",
    "seek",
    "encode",
    "decode",
    "call",
    "apply",
    "bind",
    "addEventListener",
    "removeEventListener",
    "appendChild",
    "removeChild",
    "setAttribute",
    "getAttribute",
    "createElement",
    "value",
    "args",
    "lines",
    "chars",
    "bytes",
    "top",
    "rev",
    "chain",
    "drain",
];

/// Stands for [`LIBRARY_METHODS`] in a list of method names.
pub const BUILTIN_LIBRARY_METHODS: &str = "builtin";

/// The methods in `names`, with [`BUILTIN_LIBRARY_METHODS`] spelled out.
pub fn library_methods<'a>(names: impl IntoIterator<Item = &'a str>) -> BTreeSet<String> {
    let mut methods = BTreeSet::new();
    for name in names {
        if name == BUILTIN_LIBRARY_METHODS {
            methods.extend(LIBRARY_METHODS.iter().map(|&m| m.to_owned()));
        } else {
            methods.insert(name.to_owned());
        }
    }
    methods
}

/// Scopes a reference looks in by default, nearest first.
pub const DEFAULT_REFERENCE_SCOPES: [ReferenceScope; 3] = [
    ReferenceScope::File,
    ReferenceScope::Directory,
    ReferenceScope::Project,
];
pub const DEFAULT_MAX_REFERENCE_CANDIDATES: usize = 3;

impl Default for ReferenceRules {
    fn default() -> Self {
        Self {
            scopes: DEFAULT_REFERENCE_SCOPES.to_vec(),
            max_candidates: DEFAULT_MAX_REFERENCE_CANDIDATES,
            library_methods: library_methods([BUILTIN_LIBRARY_METHODS]),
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
    /// Definitions of the name exist, but nothing shows which one is meant.
    Ambiguous {
        candidates: usize,
        reason: Ambiguity,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ambiguity {
    /// Too many definitions in the nearest scope holding any.
    TooManyDefinitions,
    /// Called on a value of unknown type by a name in
    /// [`ReferenceRules::library_methods`].
    LibraryMethod,
}

/// A reference that has definitions to link but no way to choose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmbiguousReference {
    pub name: String,
    pub kind: EdgeKind,
    pub candidates: usize,
    pub reason: Ambiguity,
}

/// Where a reference stands and how it is written.
#[derive(Debug, Clone, Copy)]
pub struct ReferenceSite<'a> {
    /// The referring file, project-relative with `/` separators, as stored.
    pub path: &'a std::path::Path,
    /// Qualified name of the definition making the reference; empty at the
    /// top level of the file.
    pub scope: &'a str,
    pub kind: &'a EdgeKind,
    pub receiver: Receiver,
    /// For a call on a value or module, the name of what it is made on.
    pub qualifier: Option<&'a Qualifier>,
    /// What is known of each part of `scope`.
    pub enclosing: &'a [&'a Qualifier],
}

/// What stands before a qualified name, and what the project knows of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Qualifier {
    pub name: String,
    /// The project's types and modules of that name.
    pub definitions: Vec<Node>,
    /// Names of the types these inherit from, directly or not.
    pub bases: Vec<String>,
}

impl Qualifier {
    /// Keeps the candidates the qualified name can mean, by the first rule
    /// that finds any.
    fn narrow(&self, candidates: &mut Vec<&Candidate>) {
        let rules: [&dyn Fn(&Candidate) -> bool; 4] = [
            &|c| c.lies_in(&self.name),
            &|c| self.bases.iter().any(|base| c.lies_in(base)),
            &|c| c.lies_in_path(&self.name),
            &|c| self.definitions.iter().any(|d| c.lies_beside(d)),
        ];
        match rules.iter().find(|rule| candidates.iter().any(|c| rule(c))) {
            Some(rule) => candidates.retain(|c| rule(c)),
            None => candidates.clear(),
        }
    }

    /// Keeps the members of the project's module, type or file of this name,
    /// if any. Returns whether a definition of that name has them, which
    /// rules out a library's.
    fn narrow_members(&self, candidates: &mut Vec<&Candidate>) -> bool {
        let is_member =
            |c: &Candidate| c.lies_in(&self.name) || self.bases.iter().any(|base| c.lies_in(base));
        if !self.definitions.is_empty() && candidates.iter().any(|c| is_member(c)) {
            candidates.retain(|c| is_member(c));
            return true;
        }
        let in_file = |c: &Candidate| {
            c.local_to.is_none() && c.node.path.file_stem() == Some(self.name.as_ref())
        };
        if candidates.iter().any(|c| in_file(c)) {
            candidates.retain(|c| in_file(c));
        } else {
            // A member of another named module is reached through its name.
            candidates.retain(|c| c.in_module.is_none());
        }
        false
    }
}

/// Keeps the files an import of `path`, made in `from`, can name. A last
/// segment ending in [`ANY_EXTENSION`] leaves the extension open.
fn narrow_to_imported(candidates: &mut Vec<&Candidate>, path: &str, from: &std::path::Path) {
    use std::path::{Component, Path, PathBuf};

    let without_extension = path.strip_suffix(ANY_EXTENSION);
    let comparable = |file: &Path| match without_extension {
        Some(_) => file.with_extension(""),
        None => file.to_path_buf(),
    };
    let wanted = Path::new(without_extension.unwrap_or(path));
    candidates.retain(|c| c.node.path != from);

    let is_relative = matches!(
        wanted.components().next(),
        Some(Component::CurDir | Component::ParentDir)
    );
    if is_relative || without_extension.is_none() {
        let mut exact = PathBuf::new();
        for part in from
            .parent()
            .unwrap_or(Path::new(""))
            .join(wanted)
            .components()
        {
            match part {
                Component::ParentDir => {
                    exact.pop();
                }
                Component::CurDir => {}
                part => exact.push(part),
            }
        }
        let is_exact = |c: &&Candidate| comparable(&c.node.path) == exact;
        // An include may also be relative to a directory given to the
        // compiler.
        if without_extension.is_some() || candidates.iter().any(is_exact) {
            candidates.retain(is_exact);
            return;
        }
    }
    let tail: PathBuf = wanted
        .components()
        .filter(|part| matches!(part, Component::Normal(_)))
        .collect();
    candidates.retain(|c| comparable(&c.node.path).ends_with(&tail));
}

/// Ends the path of an import that leaves out the file's extension.
pub const ANY_EXTENSION: &str = ".*";

/// A definition a reference may mean.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub node: Node,
    /// Qualified name of the function it is local to.
    pub local_to: Option<String>,
    /// Qualified name of the module it is a member of: in a JavaScript
    /// object, reached through the object's name.
    pub in_module: Option<String>,
}

impl Candidate {
    /// A local function can be handed out, so only a reference that is known
    /// not to be made on a value rules it out.
    fn is_visible_from(&self, site: &ReferenceSite<'_>) -> bool {
        // A Rust `use` makes a module's member a name of its own.
        let reached_by_name_only = !self.node.qualified_name.contains("::");
        if let Some(module) = &self.in_module
            && reached_by_name_only
            && site.receiver == Receiver::Name
            && !(self.node.path == site.path && encloses(module, site.scope))
        {
            return false;
        }
        let Some(function) = &self.local_to else {
            return true;
        };
        // C and C++ have no local functions: this is a misread class body.
        if site.receiver == Receiver::NameOrMember && self.node.kind == NodeKind::Function {
            return true;
        }
        let names_it_directly = site.qualifier.is_some()
            || *site.kind == EdgeKind::Imports
            || matches!(
                site.receiver,
                Receiver::Name | Receiver::NameOrMember | Receiver::Macro
            );
        !names_it_directly || (self.node.path == site.path && encloses(function, site.scope))
    }

    /// Qualified name of what the definition lies in; empty at the top level.
    fn container(&self) -> &str {
        outer_of(&self.node.qualified_name, &self.node.name)
    }

    /// Where the name alone is known: a C++ constructor carries its class's
    /// name, so it is known where the class is.
    fn known_in(&self) -> &str {
        let container = self.container();
        if self.is_constructor() {
            outer_of(container, &self.node.name)
        } else {
            container
        }
    }

    /// Whether it is a method of exactly the type `name`.
    fn is_method_of(&self, name: &str) -> bool {
        self.node.kind == NodeKind::Method && last_part(self.container()) == name
    }

    fn is_constructor(&self) -> bool {
        self.is_method_of(&self.node.name)
    }

    fn lies_in(&self, qualifier: &str) -> bool {
        self.container()
            .split("::")
            .flat_map(|part| part.split('.'))
            .any(|part| part == qualifier)
    }

    /// Rust modules are files and directories, and a crate's directory may
    /// be spelled with `-` for `_`.
    fn lies_in_path(&self, qualifier: &str) -> bool {
        self.node
            .path
            .with_extension("")
            .iter()
            .any(|part| part.to_string_lossy().replace('-', "_") == qualifier)
    }

    /// Whether the definition stands where `qualifier` does, which is how the
    /// members of a namespace or class look if a macro hides its extent.
    fn lies_beside(&self, qualifier: &Node) -> bool {
        let place = outer_of(&qualifier.qualified_name, &qualifier.name);
        encloses(self.container(), place)
            && (qualifier.kind == NodeKind::Module || self.node.path == qualifier.path)
    }

    /// How closely the definition's container encloses the reference. The
    /// top level of a file encloses only what is in that file, so it counts
    /// when the file scope decides.
    fn nearness(&self, site: &ReferenceSite<'_>, scope: ReferenceScope) -> usize {
        let container = if site.receiver == Receiver::Enclosing {
            self.container()
        } else {
            self.known_in()
        };
        if container.is_empty() {
            let encloses_by_file =
                scope == ReferenceScope::File && site.receiver != Receiver::Enclosing;
            usize::from(encloses_by_file)
        } else if encloses(container, site.scope)
            // A function of the same name in another file is another function.
            && (self.local_to.is_none() || self.node.path == site.path)
        {
            1 + container.len()
        } else {
            0
        }
    }
}

/// Separators of qualified names.
const SEPARATORS: [&str; 2] = ["::", "."];

/// `app::index` for `app::index::Database` and the name `Database`; empty
/// if nothing precedes the name.
fn outer_of<'a>(qualified: &'a str, name: &str) -> &'a str {
    let outer = qualified.strip_suffix(name).unwrap_or_default();
    SEPARATORS
        .iter()
        .find_map(|separator| outer.strip_suffix(separator))
        .unwrap_or_default()
}

/// `Database` for `app::index::Database`.
fn last_part(qualified: &str) -> &str {
    qualified.rsplit([':', '.']).next().unwrap_or_default()
}

/// Whether `inner` is `outer` or lies inside it, both qualified names.
fn encloses(outer: &str, inner: &str) -> bool {
    outer.is_empty()
        || inner.strip_prefix(outer).is_some_and(|rest| {
            rest.is_empty()
                || SEPARATORS
                    .iter()
                    .any(|separator| rest.starts_with(separator))
        })
}

/// Resolves the reference at `site` among `candidates`: the definitions of
/// its name in its language family. Left out are those the kind cannot point
/// at ([`EdgeKind::can_target`]), those that what it is made on cannot reach,
/// those local to another function, and for a qualified name those outside
/// what it is qualified with.
pub fn resolve_reference<'a>(
    site: &ReferenceSite<'_>,
    candidates: &'a [Candidate],
    rules: &ReferenceRules,
) -> Resolution<'a> {
    let mut possible: Vec<&Candidate> = candidates
        .iter()
        .filter(|c| site.kind.can_target(&c.node.kind) && site.receiver.can_reach(&c.node.kind))
        .filter(|c| c.is_visible_from(site))
        .collect();
    let on_value = matches!(site.receiver, Receiver::Value | Receiver::ValueOrModule);
    let mut is_known_member = false;
    if let Some(qualifier) = site.qualifier {
        match site.receiver {
            Receiver::File => narrow_to_imported(&mut possible, &qualifier.name, site.path),
            _ if on_value => is_known_member = qualifier.narrow_members(&mut possible),
            _ => qualifier.narrow(&mut possible),
        }
    }
    if matches!(site.receiver, Receiver::NameOrMember | Receiver::Enclosing) {
        narrow_to_own_members(&mut possible, site);
    }
    // A C++ constructor carries its class's name and often sits nearer.
    prefer(&mut possible, *site.kind == EdgeKind::References, |c| {
        c.node.kind == NodeKind::Type
    });
    prefer(&mut possible, site.receiver == Receiver::Enclosing, |c| {
        c.node.kind == NodeKind::Method
    });

    let directory = site.path.parent();
    for scope in &rules.scopes {
        let mut in_scope: Vec<&Candidate> = possible
            .iter()
            .copied()
            .filter(|c| match scope {
                ReferenceScope::File => c.node.path == site.path,
                ReferenceScope::Directory => c.node.path.parent() == directory,
                ReferenceScope::Project => true,
            })
            .collect();
        if in_scope.is_empty() {
            continue;
        }
        if matches!(
            site.receiver,
            Receiver::Name | Receiver::NameOrMember | Receiver::Enclosing
        ) {
            let nearest = in_scope.iter().map(|c| c.nearness(site, *scope)).max();
            in_scope.retain(|c| Some(c.nearness(site, *scope)) == nearest);
        }
        let library_method =
            on_value && !is_known_member && rules.library_methods.contains(&in_scope[0].node.name);
        return if library_method {
            Resolution::Ambiguous {
                candidates: in_scope.len(),
                reason: Ambiguity::LibraryMethod,
            }
        } else if meanings(&in_scope) > rules.max_candidates {
            Resolution::Ambiguous {
                candidates: in_scope.len(),
                reason: Ambiguity::TooManyDefinitions,
            }
        } else {
            Resolution::Targets(in_scope.into_iter().map(|c| &c.node).collect())
        };
    }
    Resolution::Unresolved
}

/// How many different things the candidates are: overloads in one file, and
/// a class with its constructors, are one.
fn meanings(candidates: &[&Candidate]) -> usize {
    let different: std::collections::BTreeSet<_> = candidates
        .iter()
        .map(|c| {
            let name = if c.is_constructor() {
                c.container()
            } else {
                &c.node.qualified_name
            };
            (&c.node.path, name)
        })
        .collect();
    different.len()
}

/// Keeps the methods of the enclosing types, or failing that, those they
/// inherit. Without either, a name alone means no method at all, while what
/// the enclosing object has may come from a type nobody named.
fn narrow_to_own_members(candidates: &mut Vec<&Candidate>, site: &ReferenceSite<'_>) {
    let own = |c: &Candidate| site.enclosing.iter().any(|part| c.is_method_of(&part.name));
    let inherited = |c: &Candidate| {
        let mut bases = site.enclosing.iter().flat_map(|part| &part.bases);
        bases.any(|base| c.is_method_of(base))
    };
    let is_method = |c: &Candidate| c.node.kind == NodeKind::Method && !c.is_constructor();
    if candidates.iter().any(|c| own(c) && is_method(c)) {
        candidates.retain(|c| own(c));
    } else if candidates.iter().any(|c| inherited(c) && is_method(c)) {
        candidates.retain(|c| inherited(c));
    } else if site.receiver == Receiver::NameOrMember {
        candidates.retain(|c| !is_method(c));
    }
}

/// With `applies`, keeps only the candidates `wanted` accepts, if any.
fn prefer(candidates: &mut Vec<&Candidate>, applies: bool, wanted: impl Fn(&Candidate) -> bool) {
    if applies && candidates.iter().any(|c| wanted(c)) {
        candidates.retain(|c| wanted(c));
    }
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

    /// Resolves an unqualified reference made at the top level of `path`.
    fn resolve_plain(
        path: &std::path::Path,
        kind: &EdgeKind,
        receiver: Receiver,
        candidates: &[Node],
        rules: &ReferenceRules,
    ) -> Resolution<'static> {
        let candidates: Vec<Candidate> = candidates.iter().cloned().map(visible).collect();
        let site = ReferenceSite {
            path,
            scope: "",
            kind,
            receiver,
            qualifier: None,
            enclosing: &[],
        };
        resolve_reference(&site, candidates.leak(), rules)
    }

    fn visible(node: Node) -> Candidate {
        Candidate {
            node,
            local_to: None,
            in_module: None,
        }
    }

    /// A definition by path, kind and qualified name.
    fn item(path: &str, kind: NodeKind, qualified: &str) -> Candidate {
        let name = qualified.rsplit(['.', ':']).next().unwrap();
        visible(Node {
            id: NodeId(format!("{path}#{qualified}")),
            kind,
            qualified_name: qualified.to_owned(),
            ..def(path, name)
        })
    }

    /// The ids a call in `scope` of `path` links to.
    fn called(
        path: &str,
        scope: &str,
        receiver: Receiver,
        qualifier: Option<&str>,
        candidates: &[Candidate],
    ) -> Vec<String> {
        let qualifier = qualifier.map(|name| Qualifier {
            name: name.to_owned(),
            ..Qualifier::default()
        });
        called_in(path, scope, receiver, qualifier.as_ref(), candidates)
    }

    fn called_in(
        path: &str,
        scope: &str,
        receiver: Receiver,
        qualifier: Option<&Qualifier>,
        candidates: &[Candidate],
    ) -> Vec<String> {
        let enclosing: Vec<Qualifier> = scope
            .split(['.', ':'])
            .map(|part| Qualifier {
                name: part.to_owned(),
                bases: vec![format!("{part}Base")],
                ..Qualifier::default()
            })
            .collect();
        let site = ReferenceSite {
            path: std::path::Path::new(path),
            scope,
            kind: if receiver == Receiver::File {
                &EdgeKind::Imports
            } else {
                &EdgeKind::Calls
            },
            receiver,
            qualifier,
            enclosing: &enclosing.iter().collect::<Vec<_>>(),
        };
        match resolve_reference(&site, candidates, &ReferenceRules::default()) {
            Resolution::Unresolved => Vec::new(),
            found => ids(&found),
        }
    }

    #[test]
    fn a_qualified_name_links_only_into_what_it_is_qualified_with() {
        use NodeKind::{Function, Method};
        let candidates = [
            item("t/a.cpp", Method, "TempDb::path"),
            item("src/db.h", Method, "app::Database::path"),
        ];
        let call = |qualifier| called("t/a.cpp", "f", Receiver::None, qualifier, &candidates);
        assert_eq!(call(Some("fs")), [""; 0]);
        assert_eq!(call(Some("Database")), ["src/db.h#app::Database::path"]);
        assert_eq!(call(Some("app")), ["src/db.h#app::Database::path"]);
        assert_eq!(call(None), ["t/a.cpp#TempDb::path"]);

        let modules = [
            item("crates/my-core/src/graph.rs", Function, "open"),
            item("crates/my-cli/src/main.rs", Function, "open"),
        ];
        let call = |q| {
            called(
                "crates/my-cli/src/main.rs",
                "f",
                Receiver::None,
                Some(q),
                &modules,
            )
        };
        assert_eq!(call("graph"), ["crates/my-core/src/graph.rs#open"]);
        assert_eq!(call("my_core"), ["crates/my-core/src/graph.rs#open"]);
        assert_eq!(call("serde"), [""; 0]);
    }

    #[test]
    fn a_qualified_name_reaches_inherited_members_and_those_a_macro_hides() {
        use NodeKind::{Function, Method, Module, Type};
        let call = |qualifier: &Qualifier, candidates: &[Candidate]| {
            called_in("m.cpp", "f", Receiver::None, Some(qualifier), candidates)
        };
        let inherited = Qualifier {
            name: "Square".to_owned(),
            definitions: vec![item("s.h", Type, "Square").node],
            bases: vec!["Shape".to_owned()],
        };
        let areas = [
            item("a.h", Method, "Shape::area"),
            item("b.h", Method, "Field::area"),
        ];
        assert_eq!(call(&inherited, &areas), ["a.h#Shape::area"]);

        // `detail` opened by a macro: its members look top-level.
        let namespace = Qualifier {
            name: "detail".to_owned(),
            definitions: vec![item("x.h", Module, "json::detail").node],
            ..Qualifier::default()
        };
        let adapters = [
            item("y.h", Function, "adapt"),
            item("z.h", Method, "Other::adapt"),
        ];
        assert_eq!(call(&namespace, &adapters), ["y.h#adapt"]);

        // A class cut short: its members look like its neighbors.
        let class = Qualifier {
            name: "Segment".to_owned(),
            definitions: vec![item("s.h", Type, "data::Segment").node],
            ..Qualifier::default()
        };
        let sizes = [
            item("s.h", Function, "data::size"),
            item("t.h", Function, "data::size"),
        ];
        assert_eq!(call(&class, &sizes), ["s.h#data::size"]);
    }

    #[test]
    fn a_function_inside_a_cpp_function_is_a_misread_class_and_stays_visible() {
        let candidates = [Candidate {
            local_to: Some("getData".to_owned()),
            ..item("o.h", NodeKind::Function, "getData::Object")
        }];
        let call = |receiver| called("m.cpp", "f", receiver, None, &candidates);
        assert_eq!(call(Receiver::NameOrMember), ["o.h#getData::Object"]);
        assert_eq!(call(Receiver::Name), [""; 0]);

        // The same function name in another file gives it no preference.
        let with_real = [candidates[0].clone(), item("p.h", NodeKind::Type, "Object")];
        let linked = called("m.cpp", "getData", Receiver::NameOrMember, None, &with_real);
        assert_eq!(linked.len(), 2);
    }

    #[test]
    fn a_name_alone_in_cpp_is_a_member_only_of_the_enclosing_class_or_its_bases() {
        use NodeKind::{Function, Method};
        let call = |scope, candidates: &[Candidate]| {
            called("m.cpp", scope, Receiver::NameOrMember, None, candidates)
        };
        let unrelated = item("m.cpp", Method, "Random::read");
        let inherited = item("b.h", Method, "FileBase::read");
        let own = item("f.h", Method, "app::File::read");
        let free = item("m.cpp", Function, "read");
        assert_eq!(call("main", std::slice::from_ref(&unrelated)), [""; 0]);
        assert_eq!(
            call("main", &[unrelated.clone(), free.clone()]),
            ["m.cpp#read"]
        );
        assert_eq!(
            call(
                "app::File::load",
                &[unrelated.clone(), free.clone(), inherited.clone()]
            ),
            ["b.h#FileBase::read"]
        );
        assert_eq!(
            call("app::File::load", &[unrelated, free, inherited, own]),
            ["f.h#app::File::read"]
        );
        // Naming a class calls its constructor.
        let constructor = item("r.h", Method, "Random::Random");
        assert_eq!(call("main", &[constructor]), ["r.h#Random::Random"]);
    }

    #[test]
    fn overloads_and_constructors_are_one_meaning() {
        use NodeKind::{Function, Method, Type};
        let class = [
            item("s.h", Type, "Text"),
            item("s.h", Method, "Text::Text"),
            item("s.h", Method, "Text::Text"),
            item("s.h", Method, "Text::Text"),
        ];
        let call = |candidates: &[Candidate]| {
            called("m.cpp", "f", Receiver::NameOrMember, None, candidates).len()
        };
        assert_eq!(call(&class), 4);
        let overloads: Vec<Candidate> = (0..5).map(|_| item("o.h", Function, "put")).collect();
        assert_eq!(call(&overloads), 5);
    }

    #[test]
    fn an_import_of_a_file_links_to_that_file_only() {
        let file = |path: &str| {
            let mut file = item(path, NodeKind::File, "json");
            file.node.qualified_name = path.to_owned();
            file
        };
        let candidates = [
            file("src/json.hpp"),
            file("src/json.cpp"),
            file("lib/fmt/json.hpp"),
            file("web/json.js"),
            item("tests/t.cpp", NodeKind::Type, "json"),
        ];
        let import = |from, path| called(from, "", Receiver::File, Some(path), &candidates);
        assert_eq!(import("src/a.cpp", "json.hpp"), ["src/json.hpp#json"]);
        assert_eq!(import("src/json.cpp", "json.hpp"), ["src/json.hpp#json"]);
        assert_eq!(import("src/a.cpp", "nlohmann/json.hpp"), [""; 0]);
        assert_eq!(
            import("src/a.cpp", "fmt/json.hpp"),
            ["lib/fmt/json.hpp#json"]
        );
        assert_eq!(
            import("src/a.cpp", "../fmt/json.hpp"),
            ["lib/fmt/json.hpp#json"]
        );
        assert_eq!(import("src/a.cpp", "json"), [""; 0]);
        assert_eq!(import("web/pages/a.js", "../json.*"), ["web/json.js#json"]);
        assert_eq!(import("web/pages/a.js", "./json.*"), [""; 0]);
        assert_eq!(import("web/pages/a.js", "node_modules/json.*"), [""; 0]);
    }

    #[test]
    fn a_call_on_a_module_of_the_project_means_its_member() {
        use NodeKind::{Function, Module};
        let candidates = [
            item("chat.js", Function, "WikiChat.get"),
            item("common.js", Function, "WikiCommon.get"),
            item("tok.py", Function, "get"),
        ];
        let module = Qualifier {
            name: "WikiCommon".to_owned(),
            definitions: vec![item("common.js", Module, "WikiCommon").node],
            ..Qualifier::default()
        };
        let call = |name: &Qualifier| {
            called_in(
                "chat.js",
                "f",
                Receiver::ValueOrModule,
                Some(name),
                &candidates,
            )
        };
        // `get` is also a library method, but the module is the project's.
        assert_eq!(call(&module), ["common.js#WikiCommon.get"]);

        let in_module = |path, qualified, module: &str| Candidate {
            in_module: Some(module.to_owned()),
            ..item(path, Function, qualified)
        };
        let members = [
            in_module("m.js", "WikiMermaid.render", "WikiMermaid"),
            in_module("q.js", "WikiQuery.load", "WikiQuery"),
        ];
        let unknown = Qualifier {
            name: "WikiOther".to_owned(),
            ..Qualifier::default()
        };
        let on = |name: &Qualifier| {
            called_in("e.js", "f", Receiver::ValueOrModule, Some(name), &members)
        };
        assert_eq!(on(&unknown), [""; 0]);
        let alone = |path, scope| called(path, scope, Receiver::Name, None, &members);
        assert_eq!(alone("e.js", "f"), [""; 0]);
        assert_eq!(
            alone("m.js", "WikiMermaid.init"),
            ["m.js#WikiMermaid.render"]
        );
        let rust = [in_module("lib.rs", "inner::helper", "inner")];
        assert_eq!(
            called("main.rs", "run", Receiver::Name, None, &rust),
            ["lib.rs#inner::helper"]
        );
    }

    #[test]
    fn a_name_alone_means_the_definition_in_the_innermost_enclosing_block() {
        let local = |function: &str| Candidate {
            local_to: Some(function.to_owned()),
            ..item("a.js", NodeKind::Function, &format!("{function}.render"))
        };
        let candidates = [local("trash"), local("audit")];
        let call = |path, scope, receiver| called(path, scope, receiver, None, &candidates);
        assert_eq!(call("a.js", "audit", Receiver::Name), ["a.js#audit.render"]);
        assert_eq!(
            call("a.js", "audit.page.next", Receiver::Name),
            ["a.js#audit.render"]
        );
        assert_eq!(call("a.js", "auditor", Receiver::Name), [""; 0]);
        assert_eq!(call("b.js", "audit", Receiver::Name), [""; 0]);
        assert_eq!(call("a.js", "other", Receiver::Value), [""; 0]);
        assert_eq!(call("a.js", "other", Receiver::ValueOrModule).len(), 2);
    }

    #[test]
    fn a_name_alone_and_a_call_on_the_enclosing_object_mean_different_things() {
        use NodeKind::{Function, Method};
        let candidates = [
            item("a.rs", Function, "parse"),
            item("a.rs", Method, "Lexer::parse"),
            item("a.rs", Method, "Parser::parse"),
        ];
        let call = |receiver| called("a.rs", "Parser::run", receiver, None, &candidates);
        assert_eq!(call(Receiver::Name), ["a.rs#parse"]);
        assert_eq!(call(Receiver::NameOrMember), ["a.rs#Parser::parse"]);
        assert_eq!(call(Receiver::Enclosing), ["a.rs#Parser::parse"]);
        // Inherited, or from a trait: nothing tells which.
        let elsewhere = called("a.rs", "Other::run", Receiver::Enclosing, None, &candidates);
        assert_eq!(elsewhere.len(), 2);
    }

    #[test]
    fn the_nearest_scope_with_a_definition_decides() {
        let rules = ReferenceRules::default();
        let candidates = [def("a/x.rs", "f"), def("a/y.rs", "f"), def("b/z.rs", "f")];
        let from = |p: &str| {
            resolve_plain(
                std::path::Path::new(p),
                &EdgeKind::Calls,
                Receiver::None,
                &candidates,
                &rules,
            )
        };
        assert_eq!(ids(&from("a/x.rs")), ["a/x.rs#f"]);
        assert_eq!(ids(&from("a/w.rs")), ["a/x.rs#f", "a/y.rs#f"]);
        assert_eq!(ids(&from("b/q.rs")), ["b/z.rs#f"]);
        assert_eq!(ids(&from("c/q.rs")).len(), 3);
        assert_eq!(
            resolve_plain(
                std::path::Path::new("a/x.rs"),
                &EdgeKind::Calls,
                Receiver::None,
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
            resolve_plain(
                std::path::Path::new("x/main.rs"),
                &EdgeKind::Calls,
                Receiver::None,
                &candidates,
                &rules
            ),
            Resolution::Ambiguous {
                candidates: 5,
                reason: Ambiguity::TooManyDefinitions
            }
        );
        // A nearer scope with few candidates still links.
        assert_eq!(
            ids(&resolve_plain(
                std::path::Path::new("d3/n.rs"),
                &EdgeKind::Calls,
                Receiver::None,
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
            ids(&resolve_plain(
                std::path::Path::new("x/main.rs"),
                &EdgeKind::Calls,
                Receiver::None,
                &candidates,
                &wide
            ))
            .len(),
            5
        );
    }

    #[test]
    fn builtin_in_a_list_of_library_methods_stands_for_the_built_in_names() {
        let extended = library_methods([BUILTIN_LIBRARY_METHODS, "refresh"]);
        assert_eq!(extended.len(), LIBRARY_METHODS.len() + 1);
        assert!(extended.contains("len") && extended.contains("refresh"));
        assert_eq!(library_methods(["refresh"]).len(), 1);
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
            ids(&resolve_plain(
                from,
                &EdgeKind::Calls,
                Receiver::None,
                &candidates,
                &rules
            )),
            ["b/y.rs#map"]
        );
        assert_eq!(
            ids(&resolve_plain(
                from,
                &EdgeKind::Imports,
                Receiver::None,
                &candidates,
                &rules
            )),
            ["a/x.rs#map"]
        );
        assert_eq!(
            resolve_plain(
                from,
                &EdgeKind::Inherits,
                Receiver::None,
                &candidates,
                &rules
            ),
            Resolution::Unresolved
        );
    }

    #[test]
    fn only_the_configured_scopes_are_tried() {
        let candidates = [def("a/x.rs", "f"), def("b/z.rs", "f")];
        let file_only = ReferenceRules {
            scopes: vec![ReferenceScope::File],
            max_candidates: 3,
            ..ReferenceRules::default()
        };
        assert_eq!(
            resolve_plain(
                std::path::Path::new("a/y.rs"),
                &EdgeKind::Calls,
                Receiver::None,
                &candidates,
                &file_only
            ),
            Resolution::Unresolved
        );
        assert_eq!(
            ids(&resolve_plain(
                std::path::Path::new("a/x.rs"),
                &EdgeKind::Calls,
                Receiver::None,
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

    #[test]
    fn a_call_on_a_value_links_to_methods_unless_a_library_type_may_have_them() {
        let rules = ReferenceRules::default();
        let method = |name: &str| Node {
            kind: NodeKind::Method,
            ..def("b/z.rs", name)
        };
        let resolve = |receiver, candidates: &[Node]| match resolve_plain(
            std::path::Path::new("a/x.rs"),
            &EdgeKind::Calls,
            receiver,
            candidates,
            &rules,
        ) {
            Resolution::Targets(found) => format!("{} linked", found.len()),
            Resolution::Ambiguous { candidates, reason } => format!("{candidates} {reason:?}"),
            Resolution::Unresolved => "unresolved".to_owned(),
        };
        let decode = [method("decode_row"), def("c/w.rs", "decode_row")];
        assert_eq!(resolve(Receiver::None, &decode), "2 linked");
        assert_eq!(resolve(Receiver::Value, &decode), "1 linked");
        assert_eq!(resolve(Receiver::ValueOrModule, &decode), "2 linked");
        assert_eq!(resolve(Receiver::Value, &decode[1..]), "unresolved");
        let expanded = Node {
            kind: NodeKind::Custom("macro".to_owned()),
            ..def("b/z.rs", "decode_row")
        };
        assert_eq!(resolve(Receiver::Macro, &decode), "unresolved");
        assert_eq!(resolve(Receiver::Macro, &[expanded]), "1 linked");
        assert_eq!(resolve(Receiver::None, &[method("len")]), "1 linked");
        assert_eq!(
            resolve(Receiver::Value, &[method("len")]),
            "1 LibraryMethod"
        );
    }
}
