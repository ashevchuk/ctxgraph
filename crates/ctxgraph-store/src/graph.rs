//! [`GraphStore`] on SQLite, in the same database file as the outputs.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use ctxgraph_core::graph::{
    AmbiguousReference, Binding, Candidate, Confidence, Direction, ENCLOSING_FIELD, Edge, EdgeKind,
    FileGraph, FileLink, FileLinks, FileRecord, GraphOverview, GraphStats, Node, NodeId, NodeKind,
    Qualifier, Receiver, ReferenceRules, ReferenceSite, Resolution, Score, Span, TypeOf,
    TypeOfKind, ValueType, binding_for, expand_types, resolve_reference,
};
use ctxgraph_core::traits::GraphStore;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::open::{StoreOptions, open_database};
use crate::{sql_int, storage_error};

// An enricher's node may name its own file; others take their row's path.
const NODE_COLUMNS: &str = "n.id, n.kind, n.name, n.qualified_name, coalesce(n.path, f.path), \
     n.start_byte, n.end_byte, n.start_line, n.end_line";
const NODE_COLUMN_COUNT: usize = 9;
/// The function a node `n` is local to, if any.
const LOCAL_TO: &str = "(SELECT o.qualified_name FROM edges e JOIN nodes o ON o.id = e.src
      WHERE e.dst = n.id AND e.kind = 'contains' AND o.kind IN ('function', 'method') LIMIT 1)";
/// The module a node `n` is a member of, if any.
const IN_MODULE: &str = "(SELECT o.qualified_name FROM edges e JOIN nodes o ON o.id = e.src
      WHERE e.dst = n.id AND e.kind = 'contains' AND o.kind = 'module' LIMIT 1)";
/// `files.kind` of rows extracted from source files.
const SOURCE_KIND: &str = "source";
/// `files.kind` of enricher contributions.
const ENRICHMENT_KIND: &str = "enrichment";
/// Contributions are stored under this prefix, which no path relative to
/// the project root can start with.
const ENRICHMENT_PATH_PREFIX: &str = "/enrichment/";

/// A row of `refs` and the file it is in.
struct StoredReference {
    source: String,
    name: String,
    kind: EdgeKind,
    path: String,
    receiver: Receiver,
    qualifier: Option<String>,
}

impl StoredReference {
    const COLUMNS: &str = "r.src, r.name, r.kind, rf.path, r.receiver, r.qualifier";
    const COLUMN_COUNT: usize = 6;

    /// Reads [`Self::COLUMNS`] starting at column `first`.
    fn from_row(row: &Row<'_>, first: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            source: row.get(first)?,
            name: row.get(first + 1)?,
            kind: EdgeKind::from_name(&row.get::<_, String>(first + 2)?),
            path: row.get(first + 3)?,
            receiver: Receiver::from_name(&row.get::<_, String>(first + 4)?),
            qualifier: row.get(first + 5)?,
        })
    }

    fn on_value(&self) -> bool {
        matches!(self.receiver, Receiver::Value | Receiver::ValueOrModule)
    }

    /// What the name is qualified with, as far as it decides what the name
    /// means: a call on a value stores the name of its object, which only
    /// a module's name makes a qualifier.
    fn qualifier(&self) -> Option<&str> {
        match self.receiver {
            Receiver::Value => None,
            // `os.path.join()` is qualified with the module `path`.
            Receiver::ValueOrModule => self
                .qualifier
                .as_deref()
                .and_then(|object| object.rsplit('.').next()),
            _ => self.qualifier.as_deref(),
        }
    }

    /// The name of what a call on a value is made on, if it is a variable,
    /// parameter or field of the enclosing object.
    fn object(&self) -> Option<&str> {
        let object = self.qualifier.as_deref().filter(|_| self.on_value())?;
        let name = object.strip_prefix(ENCLOSING_FIELD).unwrap_or(object);
        (!name.contains('.')).then_some(object)
    }

    /// The parts of the qualified name enclosing the reference, where they
    /// decide what it means.
    fn enclosing_names(&self) -> impl Iterator<Item = &str> {
        let decides = matches!(self.receiver, Receiver::NameOrMember | Receiver::Enclosing)
            || self.object().is_some();
        decides
            .then(|| qualified_name_in(&self.source))
            .into_iter()
            .flat_map(|scope| scope.split(['.', ':']))
            .filter(|name| !name.is_empty())
    }
}

/// A row of `bindings` and the file it is in.
struct StoredBinding {
    path: PathBuf,
    binding: Binding,
}

impl StoredBinding {
    const COLUMNS: &str = "bf.path, b.scope, b.is_field, b.name, b.types, b.inferred";

    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            path: PathBuf::from(row.get::<_, String>(0)?),
            binding: Binding {
                scope: row.get(1)?,
                is_field: row.get(2)?,
                name: row.get(3)?,
                types: row
                    .get::<_, String>(4)?
                    .split(TYPE_SEPARATOR)
                    .map(str::to_owned)
                    .collect(),
                inferred: row.get(5)?,
            },
        })
    }
}

/// Between the type names of a binding in `bindings.types`.
const TYPE_SEPARATOR: char = ' ';

/// The name a written type is known by: `Store` for `index::Store`.
fn type_name(written: &str) -> &str {
    written.rsplit([':', '.']).next().unwrap_or(written)
}

/// Finds definitions and base types by name within a language family.
trait Definitions {
    fn named(&self, name: &str, family: &str) -> ctxgraph_core::Result<Vec<Node>>;
    /// Names the type `id` inherits from.
    fn bases_of(&self, id: &NodeId) -> ctxgraph_core::Result<Vec<String>>;
    /// Variables, parameters and fields named `name`.
    fn bindings(&self, name: &str, family: &str) -> ctxgraph_core::Result<Vec<StoredBinding>>;
    /// Aliases and functions named `name`, with the types they name.
    fn type_of(&self, name: &str, family: &str) -> ctxgraph_core::Result<Vec<TypeOf>>;
}

/// Reads `kind, qualified_name, name, types` of `type_of`.
fn type_of_from_row(row: &Row<'_>) -> rusqlite::Result<TypeOf> {
    Ok(TypeOf {
        kind: TypeOfKind::from_name(&row.get::<_, String>(0)?),
        qualified_name: row.get(1)?,
        name: row.get(2)?,
        types: row
            .get::<_, String>(3)?
            .split(TYPE_SEPARATOR)
            .map(str::to_owned)
            .collect(),
    })
}

impl Definitions for SqliteGraphStore {
    fn named(&self, name: &str, family: &str) -> ctxgraph_core::Result<Vec<Node>> {
        let found = self.candidates(name, family)?;
        Ok(found.into_iter().map(|candidate| candidate.node).collect())
    }

    fn bases_of(&self, id: &NodeId) -> ctxgraph_core::Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT DISTINCT name FROM refs WHERE src = ?1 AND kind = 'inherits'")
            .map_err(storage_error)?;
        let names = stmt
            .query_map([&id.0], |row| row.get(0))
            .map_err(storage_error)?;
        names.collect::<Result<_, _>>().map_err(storage_error)
    }

    fn bindings(&self, name: &str, family: &str) -> ctxgraph_core::Result<Vec<StoredBinding>> {
        let sql = format!(
            "SELECT {} FROM bindings b JOIN files bf ON bf.id = b.file_id
             WHERE b.name = ?1 AND {} = ?2",
            StoredBinding::COLUMNS,
            self.family("bf")
        );
        let mut stmt = self.conn.prepare_cached(&sql).map_err(storage_error)?;
        let rows = stmt
            .query_map(params![name, family], StoredBinding::from_row)
            .map_err(storage_error)?;
        rows.collect::<Result<_, _>>().map_err(storage_error)
    }

    fn type_of(&self, name: &str, family: &str) -> ctxgraph_core::Result<Vec<TypeOf>> {
        let sql = format!(
            "SELECT t.kind, t.qualified_name, t.name, t.types
             FROM type_of t JOIN files tf ON tf.id = t.file_id
             WHERE t.name = ?1 AND {} = ?2",
            self.family("tf")
        );
        let mut stmt = self.conn.prepare_cached(&sql).map_err(storage_error)?;
        let rows = stmt
            .query_map(params![name, family], type_of_from_row)
            .map_err(storage_error)?;
        rows.collect::<Result<_, _>>().map_err(storage_error)
    }
}

/// Every definition of the project, for queries that need them all.
struct AllDefinitions {
    /// By name and language family.
    candidates: HashMap<(String, String), Vec<Candidate>>,
    /// Base types by node id.
    bases: HashMap<String, Vec<String>>,
    /// By name and language family.
    bindings: HashMap<(String, String), Vec<StoredBinding>>,
    /// By name and language family.
    type_of: HashMap<(String, String), Vec<TypeOf>>,
}

impl Definitions for AllDefinitions {
    fn named(&self, name: &str, family: &str) -> ctxgraph_core::Result<Vec<Node>> {
        let found = self.candidates.get(&(name.to_owned(), family.to_owned()));
        let nodes = found.into_iter().flatten().map(|c| c.node.clone());
        Ok(nodes.collect())
    }

    fn bases_of(&self, id: &NodeId) -> ctxgraph_core::Result<Vec<String>> {
        Ok(self.bases.get(&id.0).cloned().unwrap_or_default())
    }

    fn bindings(&self, name: &str, family: &str) -> ctxgraph_core::Result<Vec<StoredBinding>> {
        let found = self.bindings.get(&(name.to_owned(), family.to_owned()));
        Ok(found
            .into_iter()
            .flatten()
            .map(|b| StoredBinding {
                path: b.path.clone(),
                binding: b.binding.clone(),
            })
            .collect())
    }

    fn type_of(&self, name: &str, family: &str) -> ctxgraph_core::Result<Vec<TypeOf>> {
        let found = self.type_of.get(&(name.to_owned(), family.to_owned()));
        Ok(found.cloned().unwrap_or_default())
    }
}

/// Resolves references, remembering what the project knows of each name.
struct Resolver<'a, D> {
    definitions: &'a D,
    rules: &'a ReferenceRules,
    /// By name and language family.
    known: HashMap<(String, String), Qualifier>,
    /// By name and language family.
    bindings: HashMap<(String, String), NamedBindings>,
    /// By name and language family.
    type_of: HashMap<(String, String), Vec<TypeOf>>,
}

/// The bindings of one name, by where they can be seen from.
struct NamedBindings {
    rows: Vec<StoredBinding>,
    /// Locals and top-level names, seen only from their own file.
    by_path: HashMap<PathBuf, Vec<usize>>,
    fields: Vec<usize>,
}

impl NamedBindings {
    fn new(rows: Vec<StoredBinding>) -> Self {
        let mut by_path: HashMap<PathBuf, Vec<usize>> = HashMap::new();
        let mut fields = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            if row.binding.is_field {
                fields.push(index);
            } else {
                by_path.entry(row.path.clone()).or_default().push(index);
            }
        }
        Self {
            rows,
            by_path,
            fields,
        }
    }

    /// Those that can be seen from `path`.
    fn seen_from(&self, path: &Path) -> impl Iterator<Item = (&Path, &Binding)> {
        let local = self.by_path.get(path).into_iter().flatten();
        local.chain(&self.fields).map(|&index| {
            let row = &self.rows[index];
            (row.path.as_path(), &row.binding)
        })
    }
}

impl<'a, D: Definitions> Resolver<'a, D> {
    fn new(definitions: &'a D, rules: &'a ReferenceRules) -> Self {
        Self {
            definitions,
            rules,
            known: HashMap::new(),
            bindings: HashMap::new(),
            type_of: HashMap::new(),
        }
    }

    fn resolve<'c>(
        &mut self,
        reference: &StoredReference,
        family: &str,
        candidates: &'c [Candidate],
    ) -> ctxgraph_core::Result<Resolution<'c>> {
        if candidates.is_empty() {
            return Ok(Resolution::Unresolved);
        }
        let names = reference
            .qualifier()
            .into_iter()
            .chain(reference.enclosing_names());
        for name in names {
            self.learn(name, family)?;
        }
        let binding = match reference.object() {
            Some(object) => self.binding(reference, object, family)?,
            None => None,
        };
        let (types, inferred) = match &binding {
            Some(binding) => self.expand(binding, family)?,
            None => (Vec::new(), false),
        };
        for written in &types {
            self.learn(type_name(written), family)?;
        }
        let known = |name: &str| self.known.get(&(name.to_owned(), family.to_owned()));
        let enclosing: Vec<&Qualifier> = reference.enclosing_names().filter_map(known).collect();
        let types: Vec<ValueType<'_>> = types
            .iter()
            .filter_map(|written| {
                Some(ValueType {
                    written,
                    known: known(type_name(written))?,
                    inferred,
                })
            })
            .collect();
        let site = ReferenceSite {
            path: Path::new(&reference.path),
            scope: qualified_name_in(&reference.source),
            kind: &reference.kind,
            receiver: reference.receiver,
            qualifier: reference.qualifier().and_then(known),
            enclosing: &enclosing,
            types: &types,
        };
        Ok(resolve_reference(&site, candidates, self.rules))
    }

    /// The types of `binding`, its aliases and factories followed.
    fn expand(
        &mut self,
        binding: &Binding,
        family: &str,
    ) -> ctxgraph_core::Result<(Vec<String>, bool)> {
        let mut failed = None;
        let mut type_of = |name: &str| {
            let key = (name.to_owned(), family.to_owned());
            if !self.type_of.contains_key(&key) {
                match self.definitions.type_of(name, family) {
                    Ok(found) => {
                        self.type_of.insert(key.clone(), found);
                    }
                    Err(err) => {
                        failed = Some(err);
                        return Vec::new();
                    }
                }
            }
            self.type_of[&key].clone()
        };
        let expanded = expand_types(&binding.types, binding.inferred, &mut type_of);
        match failed {
            Some(err) => Err(err),
            None => Ok(expanded),
        }
    }

    /// The variable, parameter or field the object of a call on a value
    /// names, if the project declares it.
    fn binding(
        &mut self,
        reference: &StoredReference,
        object: &str,
        family: &str,
    ) -> ctxgraph_core::Result<Option<Binding>> {
        let name = object.strip_prefix(ENCLOSING_FIELD).unwrap_or(object);
        let key = (name.to_owned(), family.to_owned());
        if !self.bindings.contains_key(&key) {
            let found = self.definitions.bindings(name, family)?;
            self.bindings.insert(key.clone(), NamedBindings::new(found));
        }
        let known = |name: &str| self.known.get(&(name.to_owned(), family.to_owned()));
        let enclosing: Vec<&Qualifier> = reference.enclosing_names().filter_map(known).collect();
        let site = ReferenceSite {
            path: Path::new(&reference.path),
            scope: qualified_name_in(&reference.source),
            kind: &reference.kind,
            receiver: reference.receiver,
            qualifier: None,
            enclosing: &enclosing,
            types: &[],
        };
        let rows = self.bindings[&key].seen_from(site.path);
        Ok(binding_for(rows, object, &site).cloned())
    }

    /// Makes sure `known` has `name`.
    fn learn(&mut self, name: &str, family: &str) -> ctxgraph_core::Result<()> {
        let key = (name.to_owned(), family.to_owned());
        if self.known.contains_key(&key) {
            return Ok(());
        }
        let mut definitions = self.definitions.named(name, family)?;
        definitions.retain(|node| matches!(node.kind, NodeKind::Type | NodeKind::Module));
        let mut bases: Vec<String> = Vec::new();
        let mut unvisited = definitions.clone();
        while let Some(node) = unvisited.pop() {
            for base in self.definitions.bases_of(&node.id)? {
                if base != name && !bases.contains(&base) {
                    let mut types = self.definitions.named(&base, family)?;
                    types.retain(|node| node.kind == NodeKind::Type);
                    unvisited.extend(types);
                    bases.push(base);
                }
            }
        }
        let known = Qualifier {
            name: name.to_owned(),
            definitions,
            bases,
        };
        self.known.insert(key, known);
        Ok(())
    }
}

/// The qualified name in a node id, `<path>#<qualified name>[@<line>[.<n>]]`.
fn qualified_name_in(id: &str) -> &str {
    let name = id.split_once('#').map_or("", |(_, name)| name);
    match name.rsplit_once('@') {
        Some((name, line)) if line.starts_with(|c: char| c.is_ascii_digit()) => name,
        _ => name,
    }
}

fn enrichment_path(enricher: &str) -> String {
    format!("{ENRICHMENT_PATH_PREFIX}{enricher}")
}

/// A neighbor and the edge leading to it.
type Neighbor = (Edge, Node);

/// Code graph storage in one SQLite database file.
#[derive(Debug)]
pub struct SqliteGraphStore {
    conn: Connection,
    /// SQL template mapping `{file}.language` to its family key.
    family_sql: String,
    rules: ReferenceRules,
}

impl SqliteGraphStore {
    /// Every language is its own family until [`Self::with_language_families`].
    pub fn open(path: &Path, options: &StoreOptions) -> ctxgraph_core::Result<Self> {
        Ok(Self {
            conn: open_database(path, options)?,
            family_sql: "{file}.language".to_owned(),
            rules: ReferenceRules::default(),
        })
    }

    /// How references resolve to definitions (design D13).
    #[must_use]
    pub fn with_reference_rules(mut self, rules: ReferenceRules) -> Self {
        self.rules = rules;
        self
    }

    /// References resolve only to nodes whose file's language is in the
    /// same family as the referring file's.
    #[must_use]
    pub fn with_language_families(mut self, families: &[Vec<String>]) -> Self {
        let quote = |text: &str| format!("'{}'", text.replace('\'', "''"));
        let mut cases = String::new();
        for family in families {
            let key = quote(&family.join("|"));
            for language in family {
                let _ = write!(cases, " WHEN {} THEN {key}", quote(language));
            }
        }
        if !cases.is_empty() {
            self.family_sql = format!("(CASE {{file}}.language{cases} ELSE {{file}}.language END)");
        }
        self
    }

    /// The family key of the file aliased `alias` in a query.
    fn family(&self, alias: &str) -> String {
        self.family_sql.replace("{file}", alias)
    }

    fn query_nodes(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
    ) -> ctxgraph_core::Result<Vec<Node>> {
        let mut stmt = self.conn.prepare_cached(sql).map_err(storage_error)?;
        let rows = stmt
            .query_map(params, node_from_row)
            .map_err(storage_error)?;
        rows.collect::<Result<_, _>>().map_err(storage_error)
    }

    /// Definitions named `name` in files of language family `family`.
    fn candidates(&self, name: &str, family: &str) -> ctxgraph_core::Result<Vec<Candidate>> {
        let sql = format!(
            "SELECT {NODE_COLUMNS}, {LOCAL_TO}, {IN_MODULE} FROM nodes n JOIN files f ON f.id = n.file_id
             WHERE n.name = ?1 AND {} = ?2
             ORDER BY f.path, n.start_line, n.qualified_name",
            self.family("f")
        );
        let mut stmt = self.conn.prepare_cached(&sql).map_err(storage_error)?;
        let rows = stmt
            .query_map(params![name, family], candidate_from_row)
            .map_err(storage_error)?;
        rows.collect::<Result<_, _>>().map_err(storage_error)
    }

    /// Edges from the references `id` makes, and the references too
    /// ambiguous to become edges.
    fn outgoing_references(
        &self,
        id: &NodeId,
    ) -> ctxgraph_core::Result<(Vec<Neighbor>, Vec<AmbiguousReference>)> {
        let sql = format!(
            "SELECT DISTINCT {}, {}
             FROM refs r JOIN files rf ON rf.id = r.file_id
             WHERE r.src = ?1
             ORDER BY r.name, r.kind, r.receiver, r.qualifier",
            StoredReference::COLUMNS,
            self.family("rf")
        );
        let references: Vec<(StoredReference, String)> = {
            let mut stmt = self.conn.prepare_cached(&sql).map_err(storage_error)?;
            let rows = stmt
                .query_map([&id.0], |row| {
                    Ok((
                        StoredReference::from_row(row, 0)?,
                        row.get(StoredReference::COLUMN_COUNT)?,
                    ))
                })
                .map_err(storage_error)?;
            rows.collect::<Result<_, _>>().map_err(storage_error)?
        };
        let mut candidates: HashMap<(String, String), Vec<Candidate>> = HashMap::new();
        let mut resolver = Resolver::new(self, &self.rules);
        let mut edges = Vec::new();
        let mut ambiguous = Vec::new();
        let mut seen = BTreeSet::new();
        for (reference, family) in references {
            let key = (reference.name.clone(), family);
            if !candidates.contains_key(&key) {
                let found = self.candidates(&key.0, &key.1)?;
                candidates.insert(key.clone(), found);
            }
            let kind = &reference.kind;
            match resolver.resolve(&reference, &key.1, &candidates[&key])? {
                Resolution::Unresolved => {}
                Resolution::Ambiguous { candidates, reason } => {
                    if seen.insert((key.0.clone(), kind.to_string())) {
                        ambiguous.push(AmbiguousReference {
                            name: key.0.clone(),
                            kind: kind.clone(),
                            candidates,
                            reason,
                        });
                    }
                }
                Resolution::Targets(targets) => {
                    for target in targets {
                        if target.id != *id && seen.insert((target.id.0.clone(), kind.to_string()))
                        {
                            edges.push((
                                inferred_edge(id, &target.id, kind.clone()),
                                target.clone(),
                            ));
                        }
                    }
                }
            }
        }
        Ok((edges, ambiguous))
    }

    /// Edges from the references that resolve to `target`.
    fn incoming_references(&self, target: &Node) -> ctxgraph_core::Result<Vec<(Edge, Node)>> {
        let family: String = self
            .conn
            .query_row(
                &format!(
                    "SELECT {} FROM nodes n JOIN files f ON f.id = n.file_id WHERE n.id = ?1",
                    self.family("f")
                ),
                [&target.id.0],
                |row| row.get(0),
            )
            .map_err(storage_error)?;
        let candidates = self.candidates(&target.name, &family)?;
        let sql = format!(
            "SELECT DISTINCT {NODE_COLUMNS}, {}
             FROM refs r
             JOIN files rf ON rf.id = r.file_id
             JOIN nodes n ON n.id = r.src
             JOIN files f ON f.id = n.file_id
             WHERE r.name = ?1 AND {} = ?2
             ORDER BY f.path, n.start_line, n.qualified_name",
            StoredReference::COLUMNS,
            self.family("rf")
        );
        let mut stmt = self.conn.prepare_cached(&sql).map_err(storage_error)?;
        let rows = stmt
            .query_map(params![target.name, &family], |row| {
                Ok((
                    node_from_row(row)?,
                    StoredReference::from_row(row, NODE_COLUMN_COUNT)?,
                ))
            })
            .map_err(storage_error)?;
        let mut resolver = Resolver::new(self, &self.rules);
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for row in rows {
            let (source, reference) = row.map_err(storage_error)?;
            if source.id == target.id {
                continue;
            }
            let links_here = match resolver.resolve(&reference, &family, &candidates)? {
                Resolution::Targets(targets) => targets.iter().any(|t| t.id == target.id),
                Resolution::Unresolved | Resolution::Ambiguous { .. } => false,
            };
            let kind = reference.kind;
            if links_here && seen.insert((source.id.0.clone(), kind.to_string())) {
                out.push((inferred_edge(&source.id, &target.id, kind), source));
            }
        }
        Ok(out)
    }

    /// Adjacent nodes in one direction, with the edges leading to them.
    fn adjacent(&self, id: &NodeId, outgoing: bool) -> ctxgraph_core::Result<Vec<(Edge, Node)>> {
        let edge_sql = if outgoing {
            format!(
                "SELECT {NODE_COLUMNS}, e.kind, e.confidence, e.origin, e.score
                 FROM edges e JOIN nodes n ON n.id = e.dst JOIN files f ON f.id = n.file_id
                 WHERE e.src = ?1"
            )
        } else {
            format!(
                "SELECT {NODE_COLUMNS}, e.kind, e.confidence, e.origin, e.score
                 FROM edges e JOIN nodes n ON n.id = e.src JOIN files f ON f.id = n.file_id
                 WHERE e.dst = ?1"
            )
        };
        let mut out = Vec::new();
        let mut stmt = self.conn.prepare_cached(&edge_sql).map_err(storage_error)?;
        let rows = stmt
            .query_map([&id.0], |row| {
                let node = node_from_row(row)?;
                let kind = EdgeKind::from_name(&row.get::<_, String>(9)?);
                let confidence = Confidence::from_name(&row.get::<_, String>(10)?);
                let origin: Option<String> = row.get(11)?;
                let score = row
                    .get::<_, Option<u16>>(12)?
                    .and_then(Score::from_thousandths);
                Ok((node, kind, confidence, origin, score))
            })
            .map_err(storage_error)?;
        for row in rows {
            let (node, kind, confidence, origin, score) = row.map_err(storage_error)?;
            let (from, to) = if outgoing {
                (id.clone(), node.id.clone())
            } else {
                (node.id.clone(), id.clone())
            };
            out.push((
                Edge {
                    from,
                    to,
                    kind,
                    confidence,
                    score,
                    origin,
                },
                node,
            ));
        }
        if outgoing {
            out.extend(self.outgoing_references(id)?.0);
        } else if let Some(target) = self.node(id)? {
            out.extend(self.incoming_references(&target)?);
        }
        Ok(out)
    }

    /// Every alias and return type, by name and language family.
    fn all_type_of(&self) -> ctxgraph_core::Result<HashMap<(String, String), Vec<TypeOf>>> {
        let sql = format!(
            "SELECT t.kind, t.qualified_name, t.name, t.types, {}
             FROM type_of t JOIN files tf ON tf.id = t.file_id",
            self.family("tf")
        );
        let mut stmt = self.conn.prepare(&sql).map_err(storage_error)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((type_of_from_row(row)?, row.get::<_, String>(4)?))
            })
            .map_err(storage_error)?;
        let mut found: HashMap<(String, String), Vec<TypeOf>> = HashMap::new();
        for row in rows {
            let (row, family) = row.map_err(storage_error)?;
            found
                .entry((row.name.clone(), family))
                .or_default()
                .push(row);
        }
        Ok(found)
    }

    /// Every binding, by name and language family.
    fn all_bindings(&self) -> ctxgraph_core::Result<HashMap<(String, String), Vec<StoredBinding>>> {
        let sql = format!(
            "SELECT {}, {} FROM bindings b JOIN files bf ON bf.id = b.file_id",
            StoredBinding::COLUMNS,
            self.family("bf")
        );
        let mut stmt = self.conn.prepare(&sql).map_err(storage_error)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((StoredBinding::from_row(row)?, row.get::<_, String>(6)?))
            })
            .map_err(storage_error)?;
        let mut bindings: HashMap<(String, String), Vec<StoredBinding>> = HashMap::new();
        for row in rows {
            let (binding, family) = row.map_err(storage_error)?;
            bindings
                .entry((binding.binding.name.clone(), family))
                .or_default()
                .push(binding);
        }
        Ok(bindings)
    }

    /// Names each type inherits from, by node id.
    fn bases(&self) -> ctxgraph_core::Result<HashMap<String, Vec<String>>> {
        let mut stmt = self
            .conn
            .prepare("SELECT src, name FROM refs WHERE kind = 'inherits'")
            .map_err(storage_error)?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(storage_error)?;
        let mut bases: HashMap<String, Vec<String>> = HashMap::new();
        for row in rows {
            let (source, name) = row.map_err(storage_error)?;
            bases.entry(source).or_default().push(name);
        }
        Ok(bases)
    }

    /// Calls `visit` with the file, the source node id and the targets of
    /// every reference that resolves. Returns all definitions by node id.
    fn resolved_references(
        &self,
        mut visit: impl FnMut(&str, &str, &[&Node]),
    ) -> ctxgraph_core::Result<HashMap<String, Node>> {
        let mut nodes_by_id = HashMap::new();
        let mut candidates: HashMap<(String, String), Vec<Candidate>> = HashMap::new();
        {
            let sql = format!(
                "SELECT {NODE_COLUMNS}, {LOCAL_TO}, {IN_MODULE}, {} FROM nodes n JOIN files f ON f.id = n.file_id
                 ORDER BY f.path, n.start_line, n.qualified_name",
                self.family("f")
            );
            let mut stmt = self.conn.prepare(&sql).map_err(storage_error)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        candidate_from_row(row)?,
                        row.get::<_, String>(NODE_COLUMN_COUNT + 2)?,
                    ))
                })
                .map_err(storage_error)?;
            for row in rows {
                let (candidate, family) = row.map_err(storage_error)?;
                let node = &candidate.node;
                if node.kind != NodeKind::File {
                    nodes_by_id.insert(node.id.0.clone(), node.clone());
                }
                candidates
                    .entry((node.name.clone(), family))
                    .or_default()
                    .push(candidate);
            }
        }
        let definitions = AllDefinitions {
            candidates,
            bases: self.bases()?,
            bindings: self.all_bindings()?,
            type_of: self.all_type_of()?,
        };
        let mut resolver = Resolver::new(&definitions, &self.rules);
        let sql = format!(
            "SELECT {}, {} FROM refs r JOIN files rf ON rf.id = r.file_id",
            StoredReference::COLUMNS,
            self.family("rf")
        );
        let mut stmt = self.conn.prepare(&sql).map_err(storage_error)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    StoredReference::from_row(row, 0)?,
                    row.get::<_, String>(StoredReference::COLUMN_COUNT)?,
                ))
            })
            .map_err(storage_error)?;
        for row in rows {
            let (reference, family) = row.map_err(storage_error)?;
            let key = (reference.name.clone(), family);
            let Some(found) = definitions.candidates.get(&key) else {
                continue;
            };
            if let Resolution::Targets(targets) = resolver.resolve(&reference, &key.1, found)? {
                visit(&reference.path, &reference.source, &targets);
            }
        }
        Ok(nodes_by_id)
    }

    /// Resolved references per target node id, counted per reference row.
    fn reference_counts(
        &self,
    ) -> ctxgraph_core::Result<(HashMap<String, u64>, HashMap<String, Node>)> {
        let mut counts: HashMap<String, u64> = HashMap::new();
        let nodes_by_id = self.resolved_references(|_, source, targets| {
            for target in targets.iter().filter(|t| t.id.0 != source) {
                *counts.entry(target.id.0.clone()).or_default() += 1;
            }
        })?;
        Ok((counts, nodes_by_id))
    }

    /// Edges between two files, with their number.
    fn edges_between_files(&self) -> ctxgraph_core::Result<Vec<(String, String, u32)>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT coalesce(a.path, fa.path) AS source, coalesce(b.path, fb.path) AS target,
                        count(*)
                 FROM edges e
                 JOIN nodes a ON a.id = e.src JOIN files fa ON fa.id = a.file_id
                 JOIN nodes b ON b.id = e.dst JOIN files fb ON fb.id = b.file_id
                 WHERE source != target GROUP BY source, target",
            )
            .map_err(storage_error)?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(storage_error)?;
        rows.collect::<Result<_, _>>().map_err(storage_error)
    }
}

fn inferred_edge(from: &NodeId, to: &NodeId, kind: EdgeKind) -> Edge {
    Edge {
        from: from.clone(),
        to: to.clone(),
        kind,
        confidence: Confidence::Inferred,
        score: None,
        origin: None,
    }
}

impl GraphStore for SqliteGraphStore {
    fn replace_file(&self, file: &FileRecord, graph: &FileGraph) -> ctxgraph_core::Result<()> {
        let tx = self.conn.unchecked_transaction().map_err(storage_error)?;
        let path = path_text(&file.path);
        tx.execute("DELETE FROM files WHERE path = ?1", [&path])
            .map_err(storage_error)?;
        tx.execute(
            "INSERT INTO files (path, content_hash, language, extractor_version, kind)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                path,
                file.content_hash,
                file.language,
                file.extractor_version,
                SOURCE_KIND
            ],
        )
        .map_err(storage_error)?;
        insert_graph(&tx, tx.last_insert_rowid(), graph, false)?;
        tx.commit().map_err(storage_error)
    }

    fn remove_file(&self, path: &Path) -> ctxgraph_core::Result<()> {
        self.conn
            .execute("DELETE FROM files WHERE path = ?1", [path_text(path)])
            .map(|_| ())
            .map_err(storage_error)
    }

    fn file(&self, path: &Path) -> ctxgraph_core::Result<Option<FileRecord>> {
        self.conn
            .query_row(
                "SELECT path, content_hash, language, extractor_version FROM files WHERE path = ?1",
                [path_text(path)],
                |row| {
                    Ok(FileRecord {
                        path: PathBuf::from(row.get::<_, String>(0)?),
                        content_hash: row.get(1)?,
                        language: row.get(2)?,
                        extractor_version: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(storage_error)
    }

    fn file_paths(&self) -> ctxgraph_core::Result<Vec<PathBuf>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT path FROM files WHERE kind = 'source' ORDER BY path")
            .map_err(storage_error)?;
        let rows = stmt
            .query_map([], |row| Ok(PathBuf::from(row.get::<_, String>(0)?)))
            .map_err(storage_error)?;
        rows.collect::<Result<_, _>>().map_err(storage_error)
    }

    fn node(&self, id: &NodeId) -> ctxgraph_core::Result<Option<Node>> {
        Ok(self
            .query_nodes(
                &format!(
                    "SELECT {NODE_COLUMNS} FROM nodes n JOIN files f ON f.id = n.file_id
                     WHERE n.id = ?1"
                ),
                [&id.0],
            )?
            .pop())
    }

    fn find_by_name(&self, name: &str, limit: usize) -> ctxgraph_core::Result<Vec<Node>> {
        self.query_nodes(
            &format!(
                "SELECT {NODE_COLUMNS} FROM nodes n JOIN files f ON f.id = n.file_id
                 WHERE n.name = ?1 OR n.qualified_name = ?1
                 ORDER BY n.kind = 'file', n.qualified_name, f.path
                 LIMIT ?2"
            ),
            params![name, sql_int(limit)],
        )
    }

    fn nodes_in_file(&self, path: &Path) -> ctxgraph_core::Result<Vec<Node>> {
        self.query_nodes(
            &format!(
                "SELECT {NODE_COLUMNS} FROM nodes n JOIN files f ON f.id = n.file_id
                 WHERE f.path = ?1
                 ORDER BY n.start_line, n.start_byte, n.end_byte DESC"
            ),
            [path_text(path)],
        )
    }

    fn neighbors(
        &self,
        id: &NodeId,
        direction: Direction,
        kinds: &[EdgeKind],
    ) -> ctxgraph_core::Result<Vec<(Edge, Node)>> {
        let mut found = Vec::new();
        if matches!(direction, Direction::Outgoing | Direction::Both) {
            found.extend(self.adjacent(id, true)?);
        }
        if matches!(direction, Direction::Incoming | Direction::Both) {
            found.extend(self.adjacent(id, false)?);
        }
        found.retain(|(edge, _)| kinds.is_empty() || kinds.contains(&edge.kind));
        // The same neighbor can be reached by an extracted edge and by a
        // reference with the same kind; keep the first, extracted ones come
        // first.
        let mut seen = BTreeSet::new();
        found.retain(|(edge, _)| {
            seen.insert((edge.from.clone(), edge.to.clone(), edge.kind.to_string()))
        });
        Ok(found)
    }

    fn ambiguous_references(&self, id: &NodeId) -> ctxgraph_core::Result<Vec<AmbiguousReference>> {
        Ok(self.outgoing_references(id)?.1)
    }

    fn overview(&self, limit: usize) -> ctxgraph_core::Result<GraphOverview> {
        let pairs = |sql: &str| -> ctxgraph_core::Result<Vec<(String, u64)>> {
            let mut stmt = self.conn.prepare(sql).map_err(storage_error)?;
            let rows = stmt
                .query_map([sql_int(limit)], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?))
                })
                .map_err(storage_error)?;
            rows.collect::<Result<_, _>>().map_err(storage_error)
        };
        let languages = pairs(
            "SELECT language, count(*) FROM files WHERE kind = 'source' GROUP BY language
             ORDER BY 2 DESC, 1 LIMIT ?1",
        )?;
        let kinds = pairs(
            "SELECT kind, count(*) FROM nodes WHERE kind != 'file' GROUP BY kind
             ORDER BY 2 DESC, 1 LIMIT ?1",
        )?
        .into_iter()
        .map(|(kind, count)| (NodeKind::from_name(&kind), count))
        .collect();
        let largest_files = pairs(
            "SELECT f.path, count(*) FROM nodes n JOIN files f ON f.id = n.file_id
             WHERE n.kind != 'file' GROUP BY f.id ORDER BY 2 DESC, 1 LIMIT ?1",
        )?
        .into_iter()
        .map(|(path, count)| (PathBuf::from(path), count))
        .collect();

        let (mut uses, nodes) = self.reference_counts()?;
        {
            let mut stmt = self
                .conn
                .prepare("SELECT dst, count(*) FROM edges WHERE kind != 'contains' GROUP BY dst")
                .map_err(storage_error)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?))
                })
                .map_err(storage_error)?;
            for row in rows {
                let (id, count) = row.map_err(storage_error)?;
                *uses.entry(id).or_default() += count;
            }
        }
        let mut ranked: Vec<(Node, u64)> = uses
            .into_iter()
            .filter(|(_, count)| *count > 0)
            .filter_map(|(id, count)| Some((nodes.get(&id)?.clone(), count)))
            .collect();
        ranked.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| a.0.qualified_name.cmp(&b.0.qualified_name))
                .then_with(|| a.0.path.cmp(&b.0.path))
        });
        ranked.truncate(limit);
        let most_referenced = ranked;
        Ok(GraphOverview {
            stats: self.stats()?,
            languages,
            kinds,
            largest_files,
            most_referenced,
        })
    }

    fn file_links(&self) -> ctxgraph_core::Result<FileLinks> {
        struct Use {
            from: usize,
            to: usize,
            target: String,
            share: f64,
        }

        let files = self.file_paths()?;
        let index: HashMap<String, usize> = files
            .iter()
            .enumerate()
            .map(|(position, path)| (path_text(path), position))
            .collect();

        let mut uses: Vec<Use> = Vec::new();
        let mut use_counts: HashMap<String, u32> = HashMap::new();
        self.resolved_references(|path, _, targets| {
            let Some(&from) = index.get(path) else {
                return;
            };
            let share = 1.0 / f64::from(u32::try_from(targets.len()).unwrap_or(u32::MAX));
            for target in targets {
                let Some(&to) = index.get(&path_text(&target.path)) else {
                    continue;
                };
                if from != to {
                    *use_counts.entry(target.id.0.clone()).or_default() += 1;
                    uses.push(Use {
                        from,
                        to,
                        target: target.id.0.clone(),
                        share,
                    });
                }
            }
        })?;

        let mut weights: Vec<(usize, usize, f64)> = uses
            .iter()
            .map(|u| {
                (
                    u.from,
                    u.to,
                    u.share / f64::from(use_counts[&u.target]).sqrt(),
                )
            })
            .collect();
        for (source, target, count) in self.edges_between_files()? {
            if let (Some(&from), Some(&to)) = (index.get(&source), index.get(&target)) {
                weights.push((from, to, f64::from(count)));
            }
        }
        // Rows come in the order files were indexed, and sums of floats
        // depend on the order of their terms.
        weights.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)).then(a.2.total_cmp(&b.2)));
        let mut pairs: BTreeMap<(usize, usize), f64> = BTreeMap::new();
        for (from, to, weight) in weights {
            *pairs.entry((from, to)).or_default() += weight;
        }
        let links = pairs
            .into_iter()
            .map(|((from, to), weight)| FileLink { from, to, weight })
            .collect();
        Ok(FileLinks { files, links })
    }

    fn stats(&self) -> ctxgraph_core::Result<GraphStats> {
        self.conn
            .query_row(
                "SELECT (SELECT count(*) FROM files WHERE kind = 'source'), (SELECT count(*) FROM nodes),
                        (SELECT count(*) FROM edges), (SELECT count(*) FROM refs)",
                [],
                |row| {
                    Ok(GraphStats {
                        files: row.get(0)?,
                        nodes: row.get(1)?,
                        edges: row.get(2)?,
                        references: row.get(3)?,
                    })
                },
            )
            .map_err(storage_error)
    }

    fn node_at(&self, path: &Path, line: u64) -> ctxgraph_core::Result<Option<NodeId>> {
        // The innermost definition: the shortest span containing the line,
        // the later start breaking ties; the file node only as a fallback.
        self.conn
            .query_row(
                "SELECT n.id FROM nodes n JOIN files f ON f.id = n.file_id
                 WHERE f.path = ?1 AND f.kind = 'source'
                   AND (n.kind = 'file' OR (n.start_line <= ?2 AND n.end_line >= ?2))
                 ORDER BY n.kind = 'file', n.end_line - n.start_line, n.start_line DESC
                 LIMIT 1",
                params![path_text(path), line],
                |row| Ok(NodeId(row.get(0)?)),
            )
            .optional()
            .map_err(storage_error)
    }

    fn enrichment(&self, enricher: &str) -> ctxgraph_core::Result<Option<(String, String)>> {
        self.conn
            .query_row(
                "SELECT extractor_version, content_hash FROM files WHERE path = ?1 AND kind = ?2",
                params![enrichment_path(enricher), ENRICHMENT_KIND],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(storage_error)
    }

    fn enrichments(&self) -> ctxgraph_core::Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT path FROM files WHERE kind = ?1 ORDER BY path")
            .map_err(storage_error)?;
        let rows = stmt
            .query_map([ENRICHMENT_KIND], |row| row.get::<_, String>(0))
            .map_err(storage_error)?;
        rows.map(|row| {
            row.map(|path| {
                path.strip_prefix(ENRICHMENT_PATH_PREFIX)
                    .unwrap_or(&path)
                    .to_owned()
            })
        })
        .collect::<Result<_, _>>()
        .map_err(storage_error)
    }

    fn replace_enrichment(
        &self,
        enricher: &str,
        version: &str,
        state: &str,
        graph: &FileGraph,
    ) -> ctxgraph_core::Result<()> {
        let tx = self.conn.unchecked_transaction().map_err(storage_error)?;
        let path = enrichment_path(enricher);
        tx.execute("DELETE FROM files WHERE path = ?1", [&path])
            .map_err(storage_error)?;
        tx.execute(
            "INSERT INTO files (path, content_hash, language, extractor_version, kind)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![path, state, enricher, version, ENRICHMENT_KIND],
        )
        .map_err(storage_error)?;
        insert_graph(&tx, tx.last_insert_rowid(), graph, true)?;
        tx.commit().map_err(storage_error)
    }

    fn remove_enrichment(&self, enricher: &str) -> ctxgraph_core::Result<()> {
        self.conn
            .execute(
                "DELETE FROM files WHERE path = ?1 AND kind = ?2",
                params![enrichment_path(enricher), ENRICHMENT_KIND],
            )
            .map(|_| ())
            .map_err(storage_error)
    }
}

/// Inserts `graph` under the `files` row `file_id`. With `own_paths`, each
/// node's own path is stored (an enricher's nodes); otherwise nodes take
/// their row's path.
fn insert_graph(
    tx: &rusqlite::Transaction<'_>,
    file_id: i64,
    graph: &FileGraph,
    own_paths: bool,
) -> ctxgraph_core::Result<()> {
    {
        let mut insert_node = tx
            .prepare_cached(
                "INSERT INTO nodes (id, file_id, kind, name, qualified_name,
                                        start_byte, end_byte, start_line, end_line, path)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )
            .map_err(storage_error)?;
        for node in &graph.nodes {
            insert_node
                .execute(params![
                    node.id.0,
                    file_id,
                    node.kind.to_string(),
                    node.name,
                    node.qualified_name,
                    node.span.start_byte,
                    node.span.end_byte,
                    node.span.start_line,
                    node.span.end_line,
                    (own_paths && !node.path.as_os_str().is_empty()).then(|| path_text(&node.path)),
                ])
                .map_err(storage_error)?;
        }
        let mut insert_edge = tx
            .prepare_cached(
                "INSERT INTO edges (src, dst, kind, confidence, origin, file_id, score)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .map_err(storage_error)?;
        for edge in &graph.edges {
            insert_edge
                .execute(params![
                    edge.from.0,
                    edge.to.0,
                    edge.kind.to_string(),
                    edge.confidence.name(),
                    edge.origin,
                    file_id,
                    edge.score.map(Score::thousandths),
                ])
                .map_err(storage_error)?;
        }
        let mut insert_ref = tx
            .prepare_cached(
                "INSERT INTO refs (src, name, kind, line, file_id, receiver, qualifier)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .map_err(storage_error)?;
        for reference in &graph.references {
            insert_ref
                .execute(params![
                    reference.from.0,
                    reference.name,
                    reference.kind.to_string(),
                    reference.line,
                    file_id,
                    reference.receiver.name(),
                    reference.qualifier,
                ])
                .map_err(storage_error)?;
        }
        let mut insert_binding = tx
            .prepare_cached(
                "INSERT INTO bindings (file_id, scope, is_field, name, types, inferred)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )
            .map_err(storage_error)?;
        let mut insert_type_of = tx
            .prepare_cached(
                "INSERT INTO type_of (file_id, kind, qualified_name, name, types)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .map_err(storage_error)?;
        for row in &graph.type_of {
            insert_type_of
                .execute(params![
                    file_id,
                    row.kind.name(),
                    row.qualified_name,
                    row.name,
                    row.types.join(&TYPE_SEPARATOR.to_string()),
                ])
                .map_err(storage_error)?;
        }
        for binding in &graph.bindings {
            insert_binding
                .execute(params![
                    file_id,
                    binding.scope,
                    binding.is_field,
                    binding.name,
                    binding.types.join(&TYPE_SEPARATOR.to_string()),
                    binding.inferred,
                ])
                .map_err(storage_error)?;
        }
    }
    Ok(())
}

fn node_from_row(row: &Row<'_>) -> rusqlite::Result<Node> {
    Ok(Node {
        id: NodeId(row.get(0)?),
        kind: NodeKind::from_name(&row.get::<_, String>(1)?),
        name: row.get(2)?,
        qualified_name: row.get(3)?,
        path: PathBuf::from(row.get::<_, String>(4)?),
        span: Span {
            start_byte: row.get(5)?,
            end_byte: row.get(6)?,
            start_line: row.get(7)?,
            end_line: row.get(8)?,
        },
    })
}

/// Reads [`NODE_COLUMNS`] followed by [`LOCAL_TO`] and [`IN_MODULE`].
fn candidate_from_row(row: &Row<'_>) -> rusqlite::Result<Candidate> {
    Ok(Candidate {
        node: node_from_row(row)?,
        local_to: row.get(NODE_COLUMN_COUNT)?,
        in_module: row.get(NODE_COLUMN_COUNT + 1)?,
    })
}

/// Paths are stored as text; non-UTF-8 bytes are replaced.
fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
