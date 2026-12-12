//! A language-independent extractor driven by a tree-sitter tags query.
//!
//! Captures understood in the query:
//! - `@definition.<kind>` with `@name`: a node. Kinds: `function`, `method`,
//!   `class`/`type`/`interface`/`struct`/`enum` (a type), `module`/`namespace`,
//!   `constant`; anything else becomes a custom kind.
//! - `@scope.<anything>` with `@name`: no node, but definitions inside it are
//!   named under it (Rust `impl Type` blocks).
//! - `@local.scope` next to a definition's `@name`: a name prefix for that
//!   definition only (C++ `void Lexer::next()`).
//! - `@reference.<kind>` with `@name`: a use of a name. Kinds: `call`,
//!   `class`/`type`, `implementation`, `import`; anything else is custom.
//!
//! Other captures (such as `@doc`) are ignored.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use ctxgraph_core::graph::{
    Confidence, Edge, EdgeKind, FileGraph, Node, NodeId, NodeKind, Reference, Span,
};
use ctxgraph_core::traits::Extractor;
use ctxgraph_core::{Error, Result};
use tree_sitter::{Language, Parser, Query, QueryCursor, StreamingIterator};

/// Bumped whenever the extraction logic changes output for the same query.
const REVISION: u32 = 1;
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
}

/// Extracts nodes, containment edges and references with a tags query.
#[derive(Debug)]
pub struct QueryExtractor {
    spec: LanguageSpec,
    query: Query,
    version: String,
}

impl QueryExtractor {
    pub fn new(spec: LanguageSpec, query_source: &str) -> Result<Self> {
        let query = Query::new(&spec.language, query_source).map_err(|err| Error::Config {
            origin: format!("{} extractor query", spec.name),
            message: err.to_string(),
        })?;
        let hash = blake3::hash(query_source.as_bytes()).to_hex();
        let version = format!("{}-{REVISION}-{}", spec.name, &hash[..QUERY_HASH_DIGITS]);
        Ok(Self {
            spec,
            query,
            version,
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

    fn extract(&self, path: &Path, source: &[u8]) -> Result<FileGraph> {
        let mut parser = Parser::new();
        parser
            .set_language(&self.spec.language)
            .map_err(|err| Error::Other(err.to_string().into()))?;
        let tree = parser.parse(source, None).ok_or_else(|| {
            Error::Other(format!("{}: parser gave no tree", path.display()).into())
        })?;
        let (definitions, scopes, references) = self.capture(&tree, source);
        let lines = tree.root_node().end_position().row as u64 + 1;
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
        tree: &tree_sitter::Tree,
        source: &[u8],
    ) -> (Vec<Captured>, Vec<ScopeCapture>, Vec<RefCapture>) {
        let names = self.query.capture_names();
        let text = |node: tree_sitter::Node<'_>| {
            String::from_utf8_lossy(&source[node.byte_range()]).into_owned()
        };
        let mut definitions: BTreeMap<(usize, usize), Captured> = BTreeMap::new();
        let mut scopes = Vec::new();
        let mut references = Vec::new();

        let mut cursor = QueryCursor::new();
        let mut matches = cursor.matches(&self.query, tree.root_node(), source);
        while let Some(found) = matches.next() {
            let mut role = None;
            let mut name = None;
            let mut prefix = None;
            for capture in found.captures() {
                let capture_name = names[capture.index as usize];
                match capture_name {
                    "name" => name = Some(capture.node),
                    "local.scope" => prefix = Some(text(capture.node)),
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
                let raw = text(name);
                let name = if kind == EdgeKind::Imports {
                    import_stem(&raw)
                } else {
                    raw
                };
                if !name.is_empty() {
                    references.push(RefCapture {
                        kind,
                        name,
                        range: (node.start_byte(), node.end_byte()),
                        line: node.start_position().row as u64 + 1,
                    });
                }
            }
        }
        (definitions.into_values().collect(), scopes, references)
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
    qualified: Vec<String>,
    ids: Vec<NodeId>,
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
            qualified: Vec::new(),
            ids: Vec::new(),
            file_id,
        };
        builder.parents = (0..builder.definitions.len())
            .map(|i| builder.parent_of(i))
            .collect();
        for index in 0..builder.definitions.len() {
            let name = builder.qualify(index);
            builder.qualified.push(name);
        }
        builder.normalize_kinds();
        builder.ids = builder.assign_ids();
        builder
    }

    /// Innermost definition or scope enclosing definition `index`.
    fn parent_of(&self, index: usize) -> Option<Container> {
        let range = self.definitions[index].range;
        let definition = (0..self.definitions.len())
            .filter(|&i| i != index && contains(self.definitions[i].range, range))
            .min_by_key(|&i| size(self.definitions[i].range));
        let scope = (0..self.scopes.len())
            .filter(|&i| contains(self.scopes[i].range, range))
            .min_by_key(|&i| size(self.scopes[i].range));
        match (definition, scope) {
            (Some(d), Some(s)) if size(self.scopes[s].range) < size(self.definitions[d].range) => {
                Some(Container::Scope(s))
            }
            (Some(d), _) => Some(Container::Definition(d)),
            (None, Some(s)) => Some(Container::Scope(s)),
            (None, None) => None,
        }
    }

    /// Qualified name of a scope: its name under whatever encloses it.
    fn scope_name(&self, scope: usize) -> String {
        let range = self.scopes[scope].range;
        let enclosing = (0..self.qualified.len())
            .filter(|&i| contains(self.definitions[i].range, range))
            .min_by_key(|&i| size(self.definitions[i].range));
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
    /// declaration and its definition).
    fn assign_ids(&self) -> Vec<NodeId> {
        let mut used: HashMap<&str, usize> = HashMap::new();
        self.definitions
            .iter()
            .zip(&self.qualified)
            .map(|(definition, name)| {
                let count = used.entry(name).or_insert(0);
                *count += 1;
                if *count == 1 {
                    NodeId(format!("{}#{name}", self.path_text))
                } else {
                    NodeId(format!(
                        "{}#{name}@{}",
                        self.path_text, definition.start_line
                    ))
                }
            })
            .collect()
    }

    fn type_named(&self, qualified: &str) -> Option<NodeId> {
        (0..self.definitions.len())
            .find(|&i| self.qualified[i] == qualified && self.definitions[i].kind == NodeKind::Type)
            .map(|i| self.ids[i].clone())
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

    /// Who a reference belongs to. One captured on a scope's own node (Rust
    /// `impl Trait for Type`) belongs to the scope's type; `None` drops one
    /// that names that type itself (`impl Type` is not inheritance).
    fn owner_of(&self, reference: &RefCapture) -> Option<NodeId> {
        let scope = self.scopes.iter().position(|s| s.range == reference.range);
        if let Some(scope) = scope {
            if reference.kind == EdgeKind::Inherits && self.scopes[scope].name == reference.name {
                return None;
            }
            if let Some(owner) = self.type_named(&self.scope_name(scope)) {
                return Some(owner);
            }
        }
        let at = reference.range.0;
        Some(
            (0..self.definitions.len())
                .filter(|&i| self.definitions[i].range.0 <= at && at < self.definitions[i].range.1)
                .min_by_key(|&i| size(self.definitions[i].range))
                .map_or_else(|| self.file_id.clone(), |i| self.ids[i].clone()),
        )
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
                origin: None,
            });
        }
        let mut seen = HashSet::new();
        for reference in references {
            let Some(from) = self.owner_of(&reference) else {
                continue;
            };
            if seen.insert((
                from.clone(),
                reference.name.clone(),
                reference.kind.to_string(),
            )) {
                graph.references.push(Reference {
                    from,
                    name: reference.name,
                    kind: reference.kind,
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
