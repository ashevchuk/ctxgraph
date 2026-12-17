//! A language-independent extractor driven by a tree-sitter tags query.
//!
//! Captures understood in the query:
//! - `@definition.<kind>` with `@name`: a node. Kinds: `function`, `method`,
//!   `class`/`type`/`interface`/`struct`/`enum` (a type), `module`/`namespace`,
//!   `constant`; anything else becomes a custom kind.
//! - `@scope.<anything>` with `@name`: no node, but definitions inside it are
//!   named under it (Rust `impl Type` blocks).
//! - `@local.scope` next to a definition's `@name`: a name prefix for that
//!   definition only (C++ `void Lexer::next()`). Several of them in one
//!   match are joined, outermost first.
//! - `@reference.<kind>` with `@name`: a use of a name. Kinds: `call`,
//!   `class`/`type`, `implementation`, `import`; anything else is custom.
//!
//! Other captures (such as `@doc`) are ignored.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use crate::retained::RetainedTrees;
use ctxgraph_core::graph::{
    Confidence, Edge, EdgeKind, FileGraph, Node, NodeId, NodeKind, Receiver, Reference, Span,
};
use ctxgraph_core::traits::Extractor;
use ctxgraph_core::{Error, Result};
use tree_sitter::{Language, Parser, Query, QueryCursor, StreamingIterator};

/// Bumped whenever the extraction logic changes output for the same query.
const REVISION: u32 = 2;
/// How the built-in languages write the object a method runs on.
const ENCLOSING_OBJECTS: &[&str] = &["self", "this", "cls", "super", "super()"];
/// Hex digits of the query hash in an extractor version.
const QUERY_HASH_DIGITS: usize = 12;

/// What an extractor needs to know about one language.
#[derive(Debug, Clone)]
pub struct LanguageSpec {
    pub name: &'static str,
    pub extensions: &'static [&'static str],
    pub language: Language,
    /// Separator in qualified names: `::` or `.`.
    pub separator: &'static str,
    /// A definition captured on one of its parts (such as a C function
    /// declarator) spans its closest ancestor of these kinds, so the body
    /// is inside it.
    pub expand_to: &'static [&'static str],
    /// Tells this language from others sharing an extension, by content.
    pub recognizes: Option<fn(&[u8]) -> bool>,
    /// Node kinds of a member access (`a.b`), whose first child is what the
    /// member belongs to.
    pub member_access: &'static [&'static str],
    /// What calling a member says about its target.
    pub member_receiver: Receiver,
}

/// Extracts nodes, containment edges and references with a tags query.
///
/// The query is compiled on first use: compiling costs 8 to 85 ms depending
/// on the language, and a file whose hash is unchanged needs no extraction.
/// The version comes from the query text, so it is known without compiling.
pub struct QueryExtractor {
    spec: LanguageSpec,
    query_source: String,
    query: OnceLock<std::result::Result<Query, String>>,
    version: String,
    retained: RetainedTrees,
}

impl std::fmt::Debug for QueryExtractor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueryExtractor")
            .field("language", &self.spec.name)
            .field("version", &self.version)
            .field("compiled", &self.query.get().is_some())
            .finish_non_exhaustive()
    }
}

impl QueryExtractor {
    pub fn new(spec: LanguageSpec, query_source: &str) -> Result<Self> {
        let hash = blake3::hash(query_source.as_bytes()).to_hex();
        let version = format!("{}-{REVISION}-{}", spec.name, &hash[..QUERY_HASH_DIGITS]);
        Ok(Self {
            spec,
            query_source: query_source.to_owned(),
            query: OnceLock::new(),
            version,
            retained: RetainedTrees::default(),
        })
    }

    /// Compiles the query now, reporting errors in it.
    pub fn compile(&self) -> Result<()> {
        self.query().map(|_| ())
    }

    fn query(&self) -> Result<&Query> {
        self.query
            .get_or_init(|| {
                Query::new(&self.spec.language, &self.query_source).map_err(|err| err.to_string())
            })
            .as_ref()
            .map_err(|message| Error::Config {
                origin: format!("{} extractor query", self.spec.name),
                message: message.clone(),
            })
    }
}

/// A definition as captured, before nesting is worked out.
#[derive(Debug, Clone)]
struct Captured {
    kind: NodeKind,
    name: String,
    /// Byte range of the name, used to merge duplicate captures.
    name_range: (usize, usize),
    range: (usize, usize),
    start_line: u64,
    end_line: u64,
    prefix: Option<String>,
}

#[derive(Debug, Clone)]
struct ScopeCapture {
    name: String,
    range: (usize, usize),
}

#[derive(Debug, Clone)]
struct RefCapture {
    kind: EdgeKind,
    name: String,
    receiver: Receiver,
    /// Byte range of the captured reference node.
    range: (usize, usize),
    line: u64,
}

impl Extractor for QueryExtractor {
    fn language(&self) -> &str {
        self.spec.name
    }

    fn version(&self) -> &str {
        &self.version
    }

    fn extensions(&self) -> &[&str] {
        self.spec.extensions
    }

    fn recognizes(&self, source: &[u8]) -> bool {
        self.spec.recognizes.is_some_and(|matches| matches(source))
    }

    /// No built-in language starts like a markup document; Qt translations
    /// are XML named `.ts`.
    fn rejects(&self, source: &[u8]) -> bool {
        let start = source.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(source);
        let start = start.trim_ascii_start();
        start.starts_with(b"<?xml") || start.starts_with(b"<!DOCTYPE")
    }

    fn prepare(&self) -> Result<()> {
        self.compile()
    }

    fn retain_trees(&self, files: usize) {
        self.retained.set_capacity(files);
    }

    fn extract(&self, path: &Path, source: &[u8]) -> Result<FileGraph> {
        let mut parser = Parser::new();
        parser
            .set_language(&self.spec.language)
            .map_err(|err| Error::Other(err.to_string().into()))?;
        let no_tree = || Error::Other(format!("{}: parser gave no tree", path.display()).into());
        let tree = match self.retained.take_edited(path, source) {
            Some(previous) => {
                let tree = parser.parse(source, Some(&previous)).ok_or_else(no_tree)?;
                // Error recovery depends on the reused nodes, so a tree with
                // errors can differ from a full parse of the same text.
                if tree.root_node().has_error() {
                    parser.reset();
                    parser.parse(source, None).ok_or_else(no_tree)?
                } else {
                    tree
                }
            }
            None => parser.parse(source, None).ok_or_else(no_tree)?,
        };
        let (definitions, scopes, references) = self.capture(self.query()?, &tree, source);
        let lines = tree.root_node().end_position().row as u64 + 1;
        self.retained.put(path, source, tree);
        Ok(
            Builder::new(path, self.spec.separator, definitions, &scopes).finish(
                source.len(),
                lines,
                references,
            ),
        )
    }
}

impl QueryExtractor {
    fn capture(
        &self,
        query: &Query,
        tree: &tree_sitter::Tree,
        source: &[u8],
    ) -> (Vec<Captured>, Vec<ScopeCapture>, Vec<RefCapture>) {
        let names = query.capture_names();
        let text = |node: tree_sitter::Node<'_>| {
            String::from_utf8_lossy(&source[node.byte_range()]).into_owned()
        };
        let mut definitions: BTreeMap<(usize, usize), Captured> = BTreeMap::new();
        let mut scopes = Vec::new();
        let mut references = Vec::new();

        let mut cursor = QueryCursor::new();
        let mut matches = cursor.matches(query, tree.root_node(), source);
        while let Some(found) = matches.next() {
            let mut role = None;
            let mut name = None;
            let mut prefix: Option<String> = None;
            for capture in found.captures() {
                let capture_name = names[capture.index as usize];
                match capture_name {
                    "name" => name = Some(capture.node),
                    "local.scope" => {
                        let scope = text(capture.node);
                        prefix = Some(match prefix {
                            Some(outer) => format!("{outer}{}{scope}", self.spec.separator),
                            None => scope,
                        });
                    }
                    _ if capture_name.starts_with("definition.")
                        || capture_name.starts_with("reference.")
                        || capture_name.starts_with("scope.") =>
                    {
                        role = Some((capture_name, capture.node));
                    }
                    _ => {}
                }
            }
            let (Some((role, node)), Some(name)) = (role, name) else {
                continue;
            };
            // An anonymous definition (C++ `enum : uint8_t { ... }`) has an
            // empty name: nothing can refer to it, and its id would be the
            // file's.
            if text(name).is_empty() {
                continue;
            }
            if let Some(kind) = role.strip_prefix("definition.") {
                let node = self.expand(node);
                let captured = Captured {
                    kind: node_kind(kind),
                    name: text(name),
                    name_range: (name.start_byte(), name.end_byte()),
                    range: (node.start_byte(), node.end_byte()),
                    start_line: node.start_position().row as u64 + 1,
                    end_line: node.end_position().row as u64 + 1,
                    prefix,
                };
                // One name can be captured by several patterns (a Rust
                // method is also a function); the more specific kind wins.
                definitions
                    .entry(captured.name_range)
                    .and_modify(|kept| {
                        if specificity(&captured.kind) > specificity(&kept.kind) {
                            *kept = captured.clone();
                        }
                    })
                    .or_insert(captured);
            } else if role.starts_with("scope.") {
                scopes.push(ScopeCapture {
                    name: text(name),
                    range: (node.start_byte(), node.end_byte()),
                });
            } else if let Some(kind) = role.strip_prefix("reference.") {
                let kind = edge_kind(kind);
                let found_name = name;
                let raw = text(name);
                let name = if kind == EdgeKind::Imports {
                    import_stem(&raw)
                } else {
                    raw
                };
                if !name.is_empty() && !is_separate_token(found_name) {
                    let receiver = if kind == EdgeKind::Calls {
                        self.receiver(found_name, &text)
                    } else {
                        Receiver::None
                    };
                    references.push(RefCapture {
                        kind,
                        receiver,
                        name,
                        range: (node.start_byte(), node.end_byte()),
                        line: node.start_position().row as u64 + 1,
                    });
                }
            }
        }
        (definitions.into_values().collect(), scopes, references)
    }

    /// What the call of `name` is made on.
    fn receiver<'tree>(
        &self,
        name: tree_sitter::Node<'tree>,
        text: &impl Fn(tree_sitter::Node<'tree>) -> String,
    ) -> Receiver {
        match name.parent().map(|parent| parent.kind()) {
            Some("macro_invocation") => return Receiver::Macro,
            Some("token_tree") => return self.receiver_among_tokens(name, text),
            _ => {}
        }
        let mut member = name;
        // `value.cast<int>()` wraps the name in a template node.
        while let Some(parent) = member.parent()
            && parent.start_byte() == name.start_byte()
        {
            member = parent;
        }
        let Some(object) = member
            .parent()
            .filter(|parent| self.spec.member_access.contains(&parent.kind()))
            .and_then(|access| access.named_child(0))
        else {
            return Receiver::None;
        };
        if ENCLOSING_OBJECTS.contains(&text(object).as_str()) {
            Receiver::None
        } else {
            self.spec.member_receiver
        }
    }

    /// The same for a name in the unparsed arguments of a Rust macro.
    fn receiver_among_tokens<'tree>(
        &self,
        name: tree_sitter::Node<'tree>,
        text: &impl Fn(tree_sitter::Node<'tree>) -> String,
    ) -> Receiver {
        let is = |node: Option<tree_sitter::Node<'tree>>, token: &str| {
            node.is_some_and(|node| text(node) == token)
        };
        if is(name.next_sibling(), "!") {
            return Receiver::Macro;
        }
        let before = name.prev_sibling();
        if !is(before, ".") {
            return Receiver::None;
        }
        let object = before.and_then(|dot| dot.prev_sibling());
        let on_enclosing = object.is_some_and(|object| {
            ENCLOSING_OBJECTS.contains(&text(object).as_str()) && !is(object.prev_sibling(), ".")
        });
        if on_enclosing {
            Receiver::None
        } else {
            self.spec.member_receiver
        }
    }

    fn expand<'tree>(&self, node: tree_sitter::Node<'tree>) -> tree_sitter::Node<'tree> {
        if self.spec.expand_to.is_empty() || self.spec.expand_to.contains(&node.kind()) {
            return node;
        }
        let mut current = node;
        while let Some(parent) = current.parent() {
            if self.spec.expand_to.contains(&parent.kind()) {
                return parent;
            }
            current = parent;
        }
        node
    }
}

/// Whether `name` among the unparsed arguments of a macro is followed by
/// something other than its own arguments: query anchors skip punctuation,
/// so `a, (b)` matches like `a(b)`.
fn is_separate_token(name: tree_sitter::Node<'_>) -> bool {
    name.parent()
        .is_some_and(|parent| parent.kind() == "token_tree")
        && name
            .next_sibling()
            .is_none_or(|next| !matches!(next.kind(), "token_tree" | "!"))
}

/// An item that can enclose others while names are worked out.
#[derive(Debug, Clone, Copy)]
enum Container {
    Definition(usize),
    Scope(usize),
}

fn contains(outer: (usize, usize), inner: (usize, usize)) -> bool {
    outer.0 <= inner.0 && inner.1 <= outer.1 && outer != inner
}

fn size(range: (usize, usize)) -> usize {
    range.1 - range.0
}

/// Turns captures of one file into a [`FileGraph`].
struct Builder<'a> {
    path: &'a Path,
    path_text: String,
    separator: &'a str,
    definitions: Vec<Captured>,
    scopes: &'a [ScopeCapture],
    parents: Vec<Option<Container>>,
    /// Innermost definition strictly enclosing each scope.
    scope_parents: Vec<Option<usize>>,
    qualified: Vec<String>,
    ids: Vec<NodeId>,
    /// First type with a given qualified name.
    types: HashMap<String, usize>,
    scope_by_range: HashMap<(usize, usize), usize>,
    file_id: NodeId,
}

impl<'a> Builder<'a> {
    fn new(
        path: &'a Path,
        separator: &'a str,
        mut definitions: Vec<Captured>,
        scopes: &'a [ScopeCapture],
    ) -> Self {
        // Outer definitions sort before the ones they enclose.
        definitions.sort_by(|a, b| a.range.0.cmp(&b.range.0).then(b.range.1.cmp(&a.range.1)));
        let path_text = path.to_string_lossy().into_owned();
        let file_id = NodeId(format!("{path_text}#"));
        let mut builder = Self {
            path,
            path_text,
            separator,
            definitions,
            scopes,
            parents: Vec::new(),
            scope_parents: Vec::new(),
            qualified: Vec::new(),
            ids: Vec::new(),
            types: HashMap::new(),
            scope_by_range: HashMap::new(),
            file_id,
        };
        builder.link_parents();
        for index in 0..builder.definitions.len() {
            let name = builder.qualify(index);
            builder.qualified.push(name);
        }
        builder.normalize_kinds();
        builder.ids = builder.assign_ids();
        for (index, definition) in builder.definitions.iter().enumerate() {
            if definition.kind == NodeKind::Type {
                builder
                    .types
                    .entry(builder.qualified[index].clone())
                    .or_insert(index);
            }
        }
        for (index, scope) in builder.scopes.iter().enumerate() {
            builder.scope_by_range.entry(scope.range).or_insert(index);
        }
        builder
    }

    /// Finds the innermost strictly enclosing definition and scope of every
    /// definition, and the innermost enclosing definition of every scope, in
    /// one sweep: items sorted outermost-first, with a stack of the open
    /// ones. A definition's parent is the smaller of the two, the definition
    /// on a tie.
    fn link_parents(&mut self) {
        let mut items: Vec<Container> = (0..self.definitions.len())
            .map(Container::Definition)
            .chain((0..self.scopes.len()).map(Container::Scope))
            .collect();
        let range_of = |item: &Container| match *item {
            Container::Definition(i) => self.definitions[i].range,
            Container::Scope(i) => self.scopes[i].range,
        };
        items.sort_by(|a, b| {
            let (a, b) = (range_of(a), range_of(b));
            a.0.cmp(&b.0).then(b.1.cmp(&a.1))
        });
        let mut parents = vec![None; self.definitions.len()];
        let mut scope_parents = vec![None; self.scopes.len()];
        let mut open: Vec<Container> = Vec::new();
        for item in items {
            let range = range_of(&item);
            while open.last().is_some_and(|top| range_of(top).1 < range.1) {
                open.pop();
            }
            let enclosing = |want_scope: bool| {
                open.iter().rev().copied().find(|candidate| {
                    matches!(candidate, Container::Scope(_)) == want_scope
                        && contains(range_of(candidate), range)
                })
            };
            let definition = enclosing(false);
            match item {
                Container::Definition(index) => {
                    parents[index] = match (definition, enclosing(true)) {
                        (Some(d), Some(s)) if size(range_of(&s)) < size(range_of(&d)) => Some(s),
                        (Some(d), _) => Some(d),
                        (None, scope) => scope,
                    };
                }
                Container::Scope(index) => {
                    scope_parents[index] = match definition {
                        Some(Container::Definition(d)) => Some(d),
                        _ => None,
                    };
                }
            }
            open.push(item);
        }
        self.parents = parents;
        self.scope_parents = scope_parents;
    }

    /// Qualified name of a scope: its name under whatever encloses it.
    fn scope_name(&self, scope: usize) -> String {
        let enclosing = self.scope_parents[scope].filter(|&i| i < self.qualified.len());
        match enclosing {
            Some(i) => format!(
                "{}{}{}",
                self.qualified[i], self.separator, self.scopes[scope].name
            ),
            None => self.scopes[scope].name.clone(),
        }
    }

    /// Needs the qualified names of all earlier (outer) definitions.
    fn qualify(&self, index: usize) -> String {
        let definition = &self.definitions[index];
        let enclosing = match self.parents[index] {
            Some(Container::Definition(parent)) => Some(self.qualified[parent].clone()),
            Some(Container::Scope(scope)) => Some(self.scope_name(scope)),
            None => None,
        };
        // `@local.scope` names a scope written at the definition (C++
        // `int Parser::parse`), inside whatever encloses it (a namespace).
        let base = match (enclosing, &definition.prefix) {
            (Some(outer), Some(prefix)) => Some(format!("{outer}{}{prefix}", self.separator)),
            (None, Some(prefix)) => Some(prefix.clone()),
            (outer, None) => outer,
        };
        match base {
            Some(base) => format!("{base}{}{}", self.separator, definition.name),
            None => definition.name.clone(),
        }
    }

    /// Nesting, not the pattern that matched, decides between function and
    /// method: queries may call any function in a declaration list a method,
    /// and a Rust module body is one too.
    fn normalize_kinds(&mut self) {
        for index in 0..self.definitions.len() {
            let in_type = self.definitions[index].prefix.is_some()
                || match self.parents[index] {
                    Some(Container::Definition(p)) => self.definitions[p].kind == NodeKind::Type,
                    Some(Container::Scope(_)) => true,
                    None => false,
                };
            let kind = &mut self.definitions[index].kind;
            if matches!(kind, NodeKind::Function | NodeKind::Method) {
                *kind = if in_type {
                    NodeKind::Method
                } else {
                    NodeKind::Function
                };
            }
        }
    }

    /// `path#qualified`, with `@line` added to repeats (overloads, a C++
    /// declaration and its definition) and `.2`, `.3`, ... to repeats
    /// starting on the same line.
    fn assign_ids(&self) -> Vec<NodeId> {
        let mut used: HashSet<String> = HashSet::new();
        self.definitions
            .iter()
            .zip(&self.qualified)
            .map(|(definition, name)| {
                let plain = format!("{}#{name}", self.path_text);
                let at_line = format!("{plain}@{}", definition.start_line);
                let id = if !used.contains(&plain) {
                    plain
                } else if !used.contains(&at_line) {
                    at_line
                } else {
                    // Several repeats can start on one line (minified code,
                    // macros): count on from there. Fewer ids exist than
                    // definitions, so one of these is free.
                    (2..=self.definitions.len() + 2)
                        .map(|n| format!("{at_line}.{n}"))
                        .find(|candidate| !used.contains(candidate))
                        .expect("more candidates than ids in use")
                };
                used.insert(id.clone());
                NodeId(id)
            })
            .collect()
    }

    fn type_named(&self, qualified: &str) -> Option<NodeId> {
        self.types.get(qualified).map(|&i| self.ids[i].clone())
    }

    fn container_of(&self, index: usize) -> NodeId {
        // `int Parser::parse` outside its class belongs to `Parser` when the
        // class is in this file.
        if self.definitions[index].prefix.is_some()
            && let Some((owner, _)) = self.qualified[index].rsplit_once(self.separator)
            && let Some(owner) = self.type_named(owner)
        {
            return owner;
        }
        match self.parents[index] {
            Some(Container::Definition(parent)) => self.ids[parent].clone(),
            // Inside `impl Type`: contained by `Type` when it is in this file.
            Some(Container::Scope(scope)) => self
                .type_named(&self.scope_name(scope))
                .unwrap_or_else(|| self.file_id.clone()),
            None => self.file_id.clone(),
        }
    }

    fn file_node(&self, source_len: usize, lines: u64) -> Node {
        Node {
            id: self.file_id.clone(),
            kind: NodeKind::File,
            name: self
                .path
                .file_stem()
                .map_or_else(String::new, |s| s.to_string_lossy().into_owned()),
            qualified_name: self.path_text.clone(),
            path: self.path.to_path_buf(),
            span: Span {
                start_byte: 0,
                end_byte: source_len,
                start_line: 1,
                end_line: lines,
            },
        }
    }

    /// Who a reference belongs to, given the innermost definition around it.
    /// One captured on a scope's own node (Rust `impl Trait for Type`)
    /// belongs to the scope's type; `None` drops one that names that type
    /// itself (`impl Type` is not inheritance).
    fn owner_of(&self, reference: &RefCapture, innermost: Option<usize>) -> Option<NodeId> {
        if let Some(&scope) = self.scope_by_range.get(&reference.range) {
            if reference.kind == EdgeKind::Inherits && self.scopes[scope].name == reference.name {
                return None;
            }
            if let Some(owner) = self.type_named(&self.scope_name(scope)) {
                return Some(owner);
            }
        }
        Some(innermost.map_or_else(|| self.file_id.clone(), |i| self.ids[i].clone()))
    }

    /// For each position, the innermost definition containing it (start
    /// inclusive, end exclusive); `positions` may come in any order.
    fn innermost_at(&self, positions: &[usize]) -> Vec<Option<usize>> {
        let mut order: Vec<usize> = (0..positions.len()).collect();
        order.sort_by_key(|&i| positions[i]);
        let mut result = vec![None; positions.len()];
        let mut open: Vec<usize> = Vec::new();
        let mut next = 0;
        for i in order {
            let at = positions[i];
            while next < self.definitions.len() && self.definitions[next].range.0 <= at {
                let start = self.definitions[next].range.0;
                while open
                    .last()
                    .is_some_and(|&top| self.definitions[top].range.1 <= start)
                {
                    open.pop();
                }
                open.push(next);
                next += 1;
            }
            while open
                .last()
                .is_some_and(|&top| self.definitions[top].range.1 <= at)
            {
                open.pop();
            }
            result[i] =
                open.iter().rev().copied().find(|&d| {
                    self.definitions[d].range.0 <= at && at < self.definitions[d].range.1
                });
        }
        result
    }

    fn finish(self, source_len: usize, lines: u64, references: Vec<RefCapture>) -> FileGraph {
        let mut graph = FileGraph::default();
        graph.nodes.push(self.file_node(source_len, lines));
        for (index, definition) in self.definitions.iter().enumerate() {
            graph.nodes.push(Node {
                id: self.ids[index].clone(),
                kind: definition.kind.clone(),
                name: definition.name.clone(),
                qualified_name: self.qualified[index].clone(),
                path: self.path.to_path_buf(),
                span: Span {
                    start_byte: definition.range.0,
                    end_byte: definition.range.1,
                    start_line: definition.start_line,
                    end_line: definition.end_line,
                },
            });
            graph.edges.push(Edge {
                from: self.container_of(index),
                to: self.ids[index].clone(),
                kind: EdgeKind::Contains,
                confidence: Confidence::Extracted,
                score: None,
                origin: None,
            });
        }
        let positions: Vec<usize> = references.iter().map(|r| r.range.0).collect();
        let innermost = self.innermost_at(&positions);
        let mut seen = HashSet::new();
        for (reference, innermost) in references.into_iter().zip(innermost) {
            let Some(from) = self.owner_of(&reference, innermost) else {
                continue;
            };
            if seen.insert((
                from.clone(),
                reference.name.clone(),
                reference.kind.to_string(),
                reference.receiver,
            )) {
                graph.references.push(Reference {
                    from,
                    name: reference.name,
                    kind: reference.kind,
                    receiver: reference.receiver,
                    line: reference.line,
                });
            }
        }
        graph
    }
}

fn node_kind(name: &str) -> NodeKind {
    match name {
        "function" => NodeKind::Function,
        "method" => NodeKind::Method,
        "class" | "type" | "interface" | "struct" | "enum" => NodeKind::Type,
        "module" | "namespace" => NodeKind::Module,
        "constant" => NodeKind::Constant,
        other => NodeKind::Custom(other.to_owned()),
    }
}

fn edge_kind(name: &str) -> EdgeKind {
    match name {
        "call" => EdgeKind::Calls,
        "class" | "type" => EdgeKind::References,
        "implementation" => EdgeKind::Inherits,
        "import" => EdgeKind::Imports,
        other => EdgeKind::Custom(other.to_owned()),
    }
}

fn specificity(kind: &NodeKind) -> u8 {
    match kind {
        NodeKind::Method => 2,
        NodeKind::Function => 0,
        _ => 1,
    }
}

/// Extensions stripped from imported paths (`tok.h`, `./tok.js`).
const SOURCE_EXTENSIONS: &[&str] = &[
    "h", "hh", "hpp", "hxx", "c", "cc", "cpp", "cxx", "js", "mjs", "cjs", "jsx", "ts", "mts",
    "cts", "tsx", "py", "pyi", "rs",
];

/// The module an import names, as a file stem: `"./tok.js"`, `<tok.h>`,
/// `pkg.tok` and `crate::tok` all give `tok`.
fn import_stem(raw: &str) -> String {
    let trimmed = raw.trim_matches(|c| matches!(c, '"' | '\'' | '`' | '<' | '>'));
    let last = trimmed
        .rsplit(['/', '\\', ':'])
        .find(|segment| !segment.is_empty())
        .unwrap_or(trimmed);
    match last.rsplit_once('.') {
        Some((stem, extension))
            if SOURCE_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str()) =>
        {
            stem.to_owned()
        }
        // A dotted module path such as `os.path`.
        Some((_, tail)) if !tail.is_empty() => tail.to_owned(),
        _ => last.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_stems() {
        for (raw, stem) in [
            ("\"tok.h\"", "tok"),
            ("<sys/types.h>", "types"),
            ("'./lib/tok.js'", "tok"),
            ("\"../tok\"", "tok"),
            ("pkg.tok", "tok"),
            ("tok", "tok"),
            ("os.path", "path"),
        ] {
            assert_eq!(import_stem(raw), stem, "{raw}");
        }
    }
}
