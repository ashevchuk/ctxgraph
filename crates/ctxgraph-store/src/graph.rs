//! [`GraphStore`] on SQLite, in the same database file as the outputs.

mod field_calls;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ctxgraph_core::graph::{
    Ambiguity, AmbiguousReference, Binding, CALL_STEP, Candidate, Confidence, Direction,
    DynamicForm, ENCLOSING_FIELD, Edge, EdgeKind, FieldSlot, FileGraph, FileLink, FileLinks,
    FileRecord, GraphOverview, GraphStats, HELD_STEPS, ImportedFiles, Node, NodeId, NodeKind,
    Qualifier, Receiver, ReferenceRules, ReferenceSite, Resolution, Score, Span, Step, TypeOf,
    TypeOfKind, Unlinked, UnlinkedReference, ValueType, adapted_types, binding_for, expand_types,
    held_types, is_object_path, last_part, resolve_reference, same_tail, steps,
};
use ctxgraph_core::traits::GraphStore;
use field_calls::{
    FUNCTION_POINTER, FieldCalls, StoredCallArgument, StoredRegistration, ThroughField,
    value_columns,
};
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

/// The files each file imports, numbered as the resolver meets them.
#[derive(Default)]
struct ImportGraph {
    ids: FxHashMap<OsString, u32>,
    paths: Vec<PathBuf>,
    /// By file: the files its imports resolve to.
    direct: Vec<Option<Arc<[u32]>>>,
    /// By file: the files it imports, directly or not, as a bit set.
    closures: Vec<Option<Vec<u64>>>,
}

impl ImportGraph {
    fn id(&mut self, path: &Path) -> u32 {
        if let Some(&id) = self.ids.get(path.as_os_str()) {
            return id;
        }
        let id = u32::try_from(self.paths.len()).expect("fewer than 2^32 files");
        self.ids.insert(path.as_os_str().to_owned(), id);
        self.direct.push(None);
        self.closures.push(None);
        self.paths.push(path.to_path_buf());
        id
    }

    fn closure(&self, file: u32) -> Option<ImportedSet<'_>> {
        Some(ImportedSet {
            ids: &self.ids,
            bits: self.closures.get(file as usize)?.as_ref()?,
        })
    }
}

/// The files one file imports, directly or not.
#[derive(Debug)]
struct ImportedSet<'g> {
    ids: &'g FxHashMap<OsString, u32>,
    bits: &'g [u64],
}

impl ImportedSet<'_> {
    fn has(&self, file: u32) -> bool {
        has_bit(self.bits, file)
    }
}

impl ImportedFiles for ImportedSet<'_> {
    fn contains(&self, path: &Path) -> bool {
        self.ids
            .get(path.as_os_str())
            .is_some_and(|&id| has_bit(self.bits, id))
    }
}

/// `FxHash`, as rustc uses it. File paths are hashed for every candidate of
/// every reference, where `SipHash`'s resistance to chosen keys buys
/// nothing: the keys are the project's own paths.
#[derive(Default)]
struct FxHasher(u64);

const FX_MULTIPLIER: u64 = 0x517c_c1b7_2722_0a95;
const FX_ROTATION: u32 = 5;

impl std::hash::Hasher for FxHasher {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.0 = (self.0.rotate_left(FX_ROTATION) ^ u64::from_le_bytes(word))
                .wrapping_mul(FX_MULTIPLIER);
        }
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

type FxHashMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<FxHasher>>;

const BITS_PER_WORD: u32 = u64::BITS;

/// Sets bit `id`; whether it was clear.
fn insert_bit(bits: &mut Vec<u64>, id: u32) -> bool {
    let word = (id / BITS_PER_WORD) as usize;
    let mask = 1 << (id % BITS_PER_WORD);
    if bits.len() <= word {
        bits.resize(word + 1, 0);
    }
    let clear = bits[word] & mask == 0;
    bits[word] |= mask;
    clear
}

fn has_bit(bits: &[u64], id: u32) -> bool {
    bits.get((id / BITS_PER_WORD) as usize)
        .is_some_and(|word| word & (1 << (id % BITS_PER_WORD)) != 0)
}

fn union_bits(bits: &mut Vec<u64>, other: &[u64]) {
    if bits.len() < other.len() {
        bits.resize(other.len(), 0);
    }
    for (word, more) in bits.iter_mut().zip(other) {
        *word |= more;
    }
}

/// Whether what `path` imports decides among `candidates` for a reference
/// made from there: a name with definitions in several files, or a
/// definition local to another file.
fn depends_on_imports(
    kind: &EdgeKind,
    receiver: Receiver,
    candidates: &[Candidate],
    path: &Path,
) -> bool {
    let by_name = matches!(
        receiver,
        Receiver::Name | Receiver::NameOrMember | Receiver::None
    );
    // A function named as a value links only within what the file imports.
    let used_elsewhere = *kind == EdgeKind::Uses && candidates.iter().any(|c| c.node.path != path);
    let first = candidates.first().map(|c| c.node.path.as_os_str());
    let spread = candidates
        .iter()
        .any(|c| Some(c.node.path.as_os_str()) != first);
    let hidden = candidates
        .iter()
        .any(|c| c.file_local && c.node.path != path);
    by_name && (spread || used_elsewhere) || hidden
}

/// `refs.kind` of an import.
const IMPORTS: &str = "imports";

/// A row of `refs` and the file it is in.
#[derive(Clone)]
struct StoredReference {
    source: String,
    name: String,
    kind: EdgeKind,
    path: String,
    receiver: Receiver,
    qualifier: Option<String>,
    line: u64,
}

impl StoredReference {
    const COLUMNS: &str = "r.src, r.name, r.kind, rf.path, r.receiver, r.qualifier, r.line";
    const COLUMN_COUNT: usize = 7;

    /// Reads [`Self::COLUMNS`] starting at column `first`.
    fn from_row(row: &Row<'_>, first: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            source: row.get(first)?,
            name: row.get(first + 1)?,
            kind: EdgeKind::from_name(&row.get::<_, String>(first + 2)?),
            path: row.get(first + 3)?,
            receiver: Receiver::from_name(&row.get::<_, String>(first + 4)?),
            qualifier: row.get(first + 5)?,
            line: row.get(first + 6)?,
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
                .filter(|object| !object.contains(CALL_STEP))
                .and_then(|object| object.rsplit('.').next()),
            _ => self.qualifier.as_deref(),
        }
    }

    /// The object path of what a call on a value is made on.
    fn object(&self) -> Option<&str> {
        self.qualifier.as_deref().filter(|_| self.on_value())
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
    const COLUMNS: &str = "bf.path, b.scope, b.is_field, b.name, b.types, b.inferred, b.line";
    const COLUMN_COUNT: usize = 7;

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
                line: row.get(6)?,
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
    fn type_of(&self, name: &str, family: &str) -> ctxgraph_core::Result<Vec<StoredTypeOf>>;
    /// Definitions named `name`, as references resolve to them.
    fn candidates_named(&self, name: &str, family: &str) -> ctxgraph_core::Result<Vec<Candidate>>;
    /// The imports `path` makes.
    fn imports(&self, path: &Path) -> ctxgraph_core::Result<Vec<StoredReference>>;
    /// Every function or field stored in a field.
    fn registrations(&self, family: &str) -> ctxgraph_core::Result<Vec<StoredRegistration>>;
    /// The fields of the structs named `owner`.
    fn slots_of(&self, owner: &str, family: &str) -> ctxgraph_core::Result<Vec<FieldSlot>>;
    /// The fields named `name`, of any struct.
    fn slots_named(&self, name: &str, family: &str) -> ctxgraph_core::Result<Vec<FieldSlot>>;
    /// The arguments at `index` of calls of a function named `callee`.
    fn call_arguments(
        &self,
        callee: &str,
        index: u32,
        family: &str,
    ) -> ctxgraph_core::Result<Vec<StoredCallArgument>>;
}

/// A row of `type_of` and the file it is in.
#[derive(Clone)]
struct StoredTypeOf {
    path: PathBuf,
    row: TypeOf,
}

impl StoredTypeOf {
    /// The function or alias, as it is told apart from those of other files.
    fn key(&self) -> (PathBuf, String) {
        (self.path.clone(), self.row.qualified_name.clone())
    }
}

/// Columns of `field_slots` read by [`slot_from_row`].
const SLOT_COLUMNS: &str = "s.owner, s.idx, s.name, s.function_pointer";

fn slot_from_row(row: &Row<'_>) -> rusqlite::Result<FieldSlot> {
    Ok(FieldSlot {
        owner: row.get(0)?,
        index: row.get(1)?,
        name: row.get(2)?,
        function_pointer: row.get(3)?,
    })
}

/// Reads `kind, qualified_name, name, types, path` of `type_of`.
fn type_of_from_row(row: &Row<'_>) -> rusqlite::Result<StoredTypeOf> {
    Ok(StoredTypeOf {
        path: PathBuf::from(row.get::<_, String>(4)?),
        row: TypeOf {
            kind: TypeOfKind::from_name(&row.get::<_, String>(0)?),
            qualified_name: row.get(1)?,
            name: row.get(2)?,
            types: row
                .get::<_, String>(3)?
                .split(TYPE_SEPARATOR)
                .map(str::to_owned)
                .collect(),
        },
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

    fn type_of(&self, name: &str, family: &str) -> ctxgraph_core::Result<Vec<StoredTypeOf>> {
        let sql = format!(
            "SELECT t.kind, t.qualified_name, t.name, t.types, tf.path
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

    fn candidates_named(&self, name: &str, family: &str) -> ctxgraph_core::Result<Vec<Candidate>> {
        self.candidates(name, family)
    }

    fn imports(&self, path: &Path) -> ctxgraph_core::Result<Vec<StoredReference>> {
        let sql = format!(
            "SELECT {} FROM refs r JOIN files rf ON rf.id = r.file_id
             WHERE rf.path = ?1 AND r.kind = '{IMPORTS}'",
            StoredReference::COLUMNS
        );
        let mut stmt = self.conn.prepare_cached(&sql).map_err(storage_error)?;
        let rows = stmt
            .query_map([path_text(path)], |row| StoredReference::from_row(row, 0))
            .map_err(storage_error)?;
        rows.collect::<Result<_, _>>().map_err(storage_error)
    }

    fn registrations(&self, family: &str) -> ctxgraph_core::Result<Vec<StoredRegistration>> {
        Ok(self
            .stored_registrations(Some(family))?
            .into_iter()
            .map(|(row, _)| row)
            .collect())
    }

    fn slots_of(&self, owner: &str, family: &str) -> ctxgraph_core::Result<Vec<FieldSlot>> {
        self.slots_where("s.owner = ?1", owner, family)
    }

    fn slots_named(&self, name: &str, family: &str) -> ctxgraph_core::Result<Vec<FieldSlot>> {
        self.slots_where("s.name = ?1", name, family)
    }

    fn call_arguments(
        &self,
        callee: &str,
        index: u32,
        family: &str,
    ) -> ctxgraph_core::Result<Vec<StoredCallArgument>> {
        Ok(self
            .stored_call_arguments(Some((callee, index, family)))?
            .into_iter()
            .map(|(argument, _)| argument)
            .collect())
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
    type_of: HashMap<(String, String), Vec<StoredTypeOf>>,
    /// By the importing file.
    imports: HashMap<PathBuf, Vec<StoredReference>>,
    /// By language family.
    registrations: HashMap<String, Vec<StoredRegistration>>,
    /// By language family.
    slots: HashMap<String, Vec<FieldSlot>>,
    /// By language family, callee and position; only of functions that
    /// store a parameter in a field.
    call_arguments: HashMap<(String, String, u32), Vec<StoredCallArgument>>,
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

    fn type_of(&self, name: &str, family: &str) -> ctxgraph_core::Result<Vec<StoredTypeOf>> {
        let found = self.type_of.get(&(name.to_owned(), family.to_owned()));
        Ok(found.cloned().unwrap_or_default())
    }

    fn candidates_named(&self, name: &str, family: &str) -> ctxgraph_core::Result<Vec<Candidate>> {
        let found = self.candidates.get(&(name.to_owned(), family.to_owned()));
        Ok(found.cloned().unwrap_or_default())
    }

    fn imports(&self, path: &Path) -> ctxgraph_core::Result<Vec<StoredReference>> {
        Ok(self.imports.get(path).cloned().unwrap_or_default())
    }

    fn registrations(&self, family: &str) -> ctxgraph_core::Result<Vec<StoredRegistration>> {
        Ok(self.registrations.get(family).cloned().unwrap_or_default())
    }

    fn slots_of(&self, owner: &str, family: &str) -> ctxgraph_core::Result<Vec<FieldSlot>> {
        let slots = self.slots.get(family).into_iter().flatten();
        Ok(slots.filter(|slot| slot.owner == owner).cloned().collect())
    }

    fn slots_named(&self, name: &str, family: &str) -> ctxgraph_core::Result<Vec<FieldSlot>> {
        let slots = self.slots.get(family).into_iter().flatten();
        Ok(slots.filter(|slot| slot.name == name).cloned().collect())
    }

    fn call_arguments(
        &self,
        callee: &str,
        index: u32,
        family: &str,
    ) -> ctxgraph_core::Result<Vec<StoredCallArgument>> {
        let key = (family.to_owned(), callee.to_owned(), index);
        Ok(self.call_arguments.get(&key).cloned().unwrap_or_default())
    }
}

/// Resolves references, remembering what the project knows of each name.
struct Resolver<'a, D> {
    definitions: &'a D,
    rules: &'a ReferenceRules,
    known: Names<Qualifier>,
    bindings: Names<NamedBindings>,
    /// `Self` replaced by the type it means.
    type_of: Names<Arc<Vec<StoredTypeOf>>>,
    candidates: Names<Vec<Candidate>>,
    imports: ImportGraph,
    /// The types of each binding, by file, scope, name, whether a field and
    /// line.
    expanded: HashMap<(PathBuf, String, String, bool, u64), ValueTypes>,
    /// By language family, loaded when a call through a field is resolved.
    field_calls: HashMap<String, Arc<FieldCalls>>,
    /// The functions passed as a parameter, by function id, position and
    /// language family.
    parameter_targets: HashMap<(String, u32, String), Arc<Vec<Node>>>,
}

/// What a [`Resolver`] remembers, kept between resolvers of one store.
#[derive(Default)]
struct ResolverCache {
    known: Names<Qualifier>,
    bindings: Names<NamedBindings>,
    type_of: Names<Arc<Vec<StoredTypeOf>>>,
    candidates: Names<Vec<Candidate>>,
    imports: ImportGraph,
    expanded: HashMap<(PathBuf, String, String, bool, u64), ValueTypes>,
    field_calls: HashMap<String, Arc<FieldCalls>>,
    parameter_targets: HashMap<(String, u32, String), Arc<Vec<Node>>>,
}

impl std::fmt::Debug for ResolverCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolverCache")
            .field("files", &self.imports.paths.len())
            .finish_non_exhaustive()
    }
}

/// Values by language family, then by name, found without allocating.
struct Names<V>(HashMap<String, HashMap<String, V>>);

impl<V> Default for Names<V> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<V> Names<V> {
    fn get(&self, name: &str, family: &str) -> Option<&V> {
        self.0.get(family)?.get(name)
    }

    fn insert(&mut self, name: &str, family: &str, value: V) {
        let names = self.0.entry(family.to_owned()).or_default();
        names.insert(name.to_owned(), value);
    }
}

/// The function a node is local to and the module it is a member of, by
/// node id.
type Containers = HashMap<String, (Option<String>, Option<String>)>;

/// Types, and whether they are only inferred from a call.
type ValueTypes = (Vec<String>, bool);

/// Bindings initialized from one another are followed this deep.
const MAX_BINDING_DEPTH: usize = 4;
/// What a method returning the type it belongs to is written to return.
const SELF_TYPE: &str = "Self";
/// Library methods that give the value they are called on, or what it
/// holds, which counts as the same type (`Arc<Store>` is a `Store`).
const SAME_TYPE_METHODS: &[&str] = &[
    "clone",
    "to_owned",
    "borrow",
    "borrow_mut",
    "as_ref",
    "as_mut",
    "as_deref",
    "deref",
    "unwrap",
    "expect",
    "unwrap_or_default",
    "lock",
];

/// Where a value is used: a file, and the qualified name of what uses it.
#[derive(Clone, Copy)]
struct Place<'p> {
    path: &'p Path,
    scope: &'p str,
    /// From 1; 0 where no line applies.
    line: u64,
}

/// The parts of a qualified name: `app`, `Store`, `open` of `app::Store::open`.
fn scope_parts(scope: &str) -> impl Iterator<Item = &str> {
    scope.split(['.', ':']).filter(|part| !part.is_empty())
}

/// The part before the last: `Store` of `app::Store::open`.
fn owner_part(qualified: &str) -> Option<&str> {
    let parts: Vec<&str> = scope_parts(qualified).collect();
    parts.len().checked_sub(2).map(|owner| parts[owner])
}

fn push_new(out: &mut Vec<String>, found: Vec<String>) {
    for name in found {
        if !out.contains(&name) {
            out.push(name);
        }
    }
}

/// The bindings of one name, by where they can be seen from.
struct NamedBindings {
    rows: Vec<StoredBinding>,
    /// Locals and top-level names, seen from their own file.
    by_path: HashMap<PathBuf, Vec<usize>>,
    /// Top-level names, also seen from the files importing theirs, with
    /// the number of their file in [`ImportGraph`].
    top_level: Vec<(usize, u32)>,
    fields: Vec<usize>,
}

impl NamedBindings {
    fn new(rows: Vec<StoredBinding>, imports: &mut ImportGraph) -> Self {
        let mut by_path: HashMap<PathBuf, Vec<usize>> = HashMap::new();
        let mut top_level = Vec::new();
        let mut fields = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            if row.binding.is_field {
                fields.push(index);
            } else {
                by_path.entry(row.path.clone()).or_default().push(index);
                if row.binding.scope.is_empty() {
                    top_level.push((index, imports.id(&row.path)));
                }
            }
        }
        Self {
            rows,
            by_path,
            top_level,
            fields,
        }
    }

    /// Whether some top-level names lie in files other than `path`.
    fn top_level_outside(&self, path: &Path) -> bool {
        self.top_level
            .iter()
            .any(|&(index, _)| self.rows[index].path != path)
    }

    /// Those that can be seen from `path`, which imports `imported`.
    fn seen_from<'s>(
        &'s self,
        path: &'s Path,
        imported: Option<&'s ImportedSet<'s>>,
    ) -> impl Iterator<Item = (&'s Path, &'s Binding)> {
        let local = self.by_path.get(path).into_iter().flatten();
        let elsewhere = self
            .top_level
            .iter()
            .filter(move |&&(index, file)| {
                imported.is_some_and(|set| set.has(file)) && self.rows[index].path != path
            })
            .map(|(index, _)| index);
        local.chain(elsewhere).chain(&self.fields).map(|&index| {
            let row = &self.rows[index];
            (row.path.as_path(), &row.binding)
        })
    }
}

impl<'a, D: Definitions> Resolver<'a, D> {
    fn new(definitions: &'a D, rules: &'a ReferenceRules) -> Self {
        Self::with_cache(definitions, rules, ResolverCache::default())
    }

    fn with_cache(definitions: &'a D, rules: &'a ReferenceRules, cache: ResolverCache) -> Self {
        Self {
            definitions,
            rules,
            known: cache.known,
            bindings: cache.bindings,
            type_of: cache.type_of,
            candidates: cache.candidates,
            imports: cache.imports,
            expanded: cache.expanded,
            field_calls: cache.field_calls,
            parameter_targets: cache.parameter_targets,
        }
    }

    fn into_cache(self) -> ResolverCache {
        ResolverCache {
            known: self.known,
            bindings: self.bindings,
            type_of: self.type_of,
            candidates: self.candidates,
            imports: self.imports,
            expanded: self.expanded,
            field_calls: self.field_calls,
            parameter_targets: self.parameter_targets,
        }
    }

    /// The number of `path` in `imports`, its imports followed, where
    /// they are `needed`.
    fn imported_for(
        &mut self,
        path: &Path,
        needed: bool,
        family: &str,
    ) -> ctxgraph_core::Result<Option<u32>> {
        if !needed {
            return Ok(None);
        }
        let file = self.imports.id(path);
        self.follow_imports(file, family)?;
        Ok(Some(file))
    }

    /// Records the files `file` imports, directly or through the files
    /// those import.
    fn follow_imports(&mut self, file: u32, family: &str) -> ctxgraph_core::Result<()> {
        if self.imports.closures[file as usize].is_some() {
            return Ok(());
        }
        let mut found = Vec::new();
        let mut unvisited = vec![file];
        while let Some(current) = unvisited.pop() {
            for &target in self.direct_imports(current, family)?.iter() {
                if !insert_bit(&mut found, target) {
                    continue;
                }
                match &self.imports.closures[target as usize] {
                    Some(followed) => union_bits(&mut found, followed),
                    None => unvisited.push(target),
                }
            }
        }
        self.imports.closures[file as usize] = Some(found);
        Ok(())
    }

    /// The files the imports of `file` resolve to.
    fn direct_imports(&mut self, file: u32, family: &str) -> ctxgraph_core::Result<Arc<[u32]>> {
        if let Some(found) = &self.imports.direct[file as usize] {
            return Ok(Arc::clone(found));
        }
        let path = self.imports.paths[file as usize].clone();
        let mut targets = Vec::new();
        for import in self.definitions.imports(&path)? {
            let Some(written) = import.qualifier.as_deref() else {
                continue;
            };
            if self.candidates.get(&import.name, family).is_none() {
                let candidates = self.definitions.candidates_named(&import.name, family)?;
                self.candidates.insert(&import.name, family, candidates);
            }
            let candidates = self
                .candidates
                .get(&import.name, family)
                .map_or(&[][..], Vec::as_slice);
            let target = Qualifier {
                name: written.to_owned(),
                definitions: Vec::new(),
                bases: Vec::new(),
            };
            let site = ReferenceSite {
                path: &path,
                line: 0,
                scope: "",
                kind: &import.kind,
                receiver: Receiver::File,
                qualifier: Some(&target),
                enclosing: &[],
                types: &[],
                imported: None,
            };
            if let Resolution::Targets(nodes) = resolve_reference(&site, candidates, self.rules) {
                targets.extend(nodes.iter().map(|node| node.path.clone()));
            }
        }
        let found: Arc<[u32]> = targets
            .iter()
            .map(|target| self.imports.id(target))
            .collect();
        self.imports.direct[file as usize] = Some(Arc::clone(&found));
        Ok(found)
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
        let place = Place {
            path: Path::new(&reference.path),
            scope: qualified_name_in(&reference.source),
            line: reference.line,
        };
        let (types, inferred) = match reference.object() {
            Some(object) => self.value_types(place, object, family, 0)?,
            None => (Vec::new(), false),
        };
        for written in &types {
            self.learn(type_name(written), family)?;
        }
        let path = Path::new(&reference.path);
        let needed = depends_on_imports(&reference.kind, reference.receiver, candidates, path);
        let imported = self.imported_for(path, needed, family)?;
        let imported = imported.and_then(|file| self.imports.closure(file));
        let known = |name: &str| self.known.get(name, family);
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
            line: reference.line,
            scope: qualified_name_in(&reference.source),
            kind: &reference.kind,
            receiver: reference.receiver,
            qualifier: reference.qualifier().and_then(known),
            enclosing: &enclosing,
            types: &types,
            imported: imported.as_ref().map(|set| set as &dyn ImportedFiles),
        };
        Ok(resolve_reference(&site, candidates, self.rules))
    }

    /// Why `reference`, which [`Self::resolve`] left unresolved, links to
    /// nothing; `has_candidates` tells whether its name has definitions.
    fn why_unresolved(
        &mut self,
        reference: &StoredReference,
        family: &str,
        has_candidates: bool,
    ) -> ctxgraph_core::Result<Unlinked> {
        let types = match reference.object() {
            Some(object) => {
                let place = Place {
                    path: Path::new(&reference.path),
                    scope: qualified_name_in(&reference.source),
                    line: reference.line,
                };
                self.value_types(place, object, family, 0)?.0
            }
            None => Vec::new(),
        };
        for written in &types {
            let fields =
                self.field_types(std::slice::from_ref(written), &reference.name, family, 0)?;
            let pointer_field = self
                .definitions
                .slots_of(type_name(written), family)?
                .iter()
                .any(|slot| slot.name == reference.name && slot.function_pointer);
            if !fields.is_empty() || pointer_field {
                return Ok(Unlinked::ThroughField {
                    owner: type_name(written).to_owned(),
                });
            }
        }
        let Some(first) = types.first() else {
            return Ok(match reference.qualifier() {
                _ if !has_candidates => Unlinked::NoDefinition,
                Some(qualifier) => Unlinked::OutsideQualifier(qualifier.to_owned()),
                None => Unlinked::OutOfReach,
            });
        };
        let mut project_type = None;
        for written in &types {
            if self.is_project_type(written, family)? {
                project_type = Some(type_name(written));
                break;
            }
        }
        let Some(name) = project_type else {
            return Ok(Unlinked::LibraryType(type_name(first).to_owned()));
        };
        // A member the graph does not know may come from a library base
        // (`QApplication::exec`).
        let bases = self
            .known
            .get(name, family)
            .map_or_default(|known| known.bases.clone());
        for base in &bases {
            if !self.is_project_type(base, family)? {
                return Ok(Unlinked::LibraryType(type_name(base).to_owned()));
            }
        }
        Ok(if has_candidates {
            Unlinked::OutOfReach
        } else {
            Unlinked::NoMember(name.to_owned())
        })
    }

    /// Whether the project defines the type written so, as far as its
    /// qualifiers tell (`sigrok::HardwareDevice` is not
    /// `pv::devices::HardwareDevice`).
    fn is_project_type(&mut self, written: &str, family: &str) -> ctxgraph_core::Result<bool> {
        let name = type_name(written);
        self.learn(name, family)?;
        Ok(self.known.get(name, family).is_some_and(|known| {
            known
                .definitions
                .iter()
                .any(|d| same_tail(&d.qualified_name, written))
        }))
    }

    /// The types of what an object path stands for at `place`; none where
    /// a step's type is unknown.
    fn value_types(
        &mut self,
        place: Place<'_>,
        path: &str,
        family: &str,
        depth: usize,
    ) -> ctxgraph_core::Result<ValueTypes> {
        let steps = steps(path);
        let Some((mut types, mut inferred, taken)) =
            self.head_types(place, &steps, family, depth)?
        else {
            return Ok((Vec::new(), false));
        };
        for step in &steps[taken..] {
            if types.is_empty() {
                break;
            }
            types = if !step.call && HELD_STEPS.contains(&step.name) {
                held_types(&types, step.name)
            } else if step.call {
                let returned = self.method_returns(&types, step.name, family)?;
                // A library method that iterates, where the project has none.
                match adapted_types(&types, step.name).filter(|_| returned.is_empty()) {
                    Some(adapted) => adapted,
                    None => returned,
                }
            } else {
                self.field_types(&types, step.name, family, depth)?
            };
            inferred = false;
        }
        Ok((types, inferred))
    }

    /// The types of the first steps of an object path that have one
    /// together, and how many steps that is.
    fn head_types(
        &mut self,
        place: Place<'_>,
        steps: &[Step<'_>],
        family: &str,
        depth: usize,
    ) -> ctxgraph_core::Result<Option<(Vec<String>, bool, usize)>> {
        let Some(first) = steps.first() else {
            return Ok(None);
        };
        if !first.call && first.name == ENCLOSING_FIELD.trim_end_matches('.') {
            return Ok(match steps.get(1) {
                Some(field) if !field.call => {
                    let object = format!("{ENCLOSING_FIELD}{}", field.name);
                    let found = self.binding_types(place, &object, family, depth)?;
                    found.map(|(types, inferred)| (types, inferred, 2))
                }
                _ => {
                    let found = self.enclosing_type(place, family)?;
                    found.map(|name| (vec![name], false, 1))
                }
            });
        }
        if !first.call
            && let Some((types, inferred)) = self.binding_types(place, first.name, family, depth)?
        {
            return Ok(Some((types, inferred, 1)));
        }
        // A function, possibly reached through a module or type: `models.make()`.
        let Some(call) = steps.iter().position(|step| step.call) else {
            return Ok(None);
        };
        let written: Vec<&str> = steps[..=call].iter().map(|step| step.name).collect();
        let written = written.join(".");
        let visible = self.visible_functions(place, &written, family)?;
        let (types, inferred) = self.expand_written(&[written], true, visible.as_ref(), family)?;
        Ok(Some((types, inferred, call + 1)))
    }

    /// The types of the bindings `object` names at `place`, if any.
    fn binding_types(
        &mut self,
        place: Place<'_>,
        object: &str,
        family: &str,
        depth: usize,
    ) -> ctxgraph_core::Result<Option<ValueTypes>> {
        match self.binding(place, object, family)? {
            Some((path, binding)) => {
                Ok(Some(self.binding_types_of(&path, &binding, family, depth)?))
            }
            None => Ok(None),
        }
    }

    /// The types of a binding: aliases, factories and the object paths of
    /// its initializer followed.
    fn binding_types_of(
        &mut self,
        path: &Path,
        binding: &Binding,
        family: &str,
        depth: usize,
    ) -> ctxgraph_core::Result<ValueTypes> {
        if depth >= MAX_BINDING_DEPTH {
            return Ok((Vec::new(), false));
        }
        let key = (
            path.to_owned(),
            binding.scope.clone(),
            binding.name.clone(),
            binding.is_field,
            binding.line,
        );
        if let Some(done) = self.expanded.get(&key) {
            return Ok(done.clone());
        }
        // Initialized from itself, directly or not: no type.
        self.expanded.insert(key.clone(), (Vec::new(), false));
        let place = Place {
            path,
            scope: &binding.scope,
            line: binding.line,
        };
        let mut types = Vec::new();
        let mut inferred = true;
        for written in &binding.types {
            let (found, found_inferred) = if is_object_path(written) {
                self.value_types(place, written, family, depth + 1)?
            } else {
                let visible = if binding.inferred {
                    self.visible_functions(place, written, family)?
                } else {
                    None
                };
                let written = std::slice::from_ref(written);
                self.expand_written(written, binding.inferred, visible.as_ref(), family)?
            };
            inferred &= found_inferred;
            push_new(&mut types, found);
        }
        let expanded = (types, inferred && binding.inferred);
        self.expanded.insert(key, expanded.clone());
        Ok(expanded)
    }

    /// `written` with aliases replaced, and, if inferred, a name that is a
    /// function by what it returns; of functions, only those in `visible`
    /// count when it is given.
    fn expand_written(
        &mut self,
        written: &[String],
        inferred: bool,
        visible: Option<&HashSet<(PathBuf, String)>>,
        family: &str,
    ) -> ctxgraph_core::Result<ValueTypes> {
        let mut failed = None;
        let mut type_of = |name: &str| match self.type_rows(name, family) {
            Ok(rows) => rows
                .iter()
                .filter(|r| {
                    r.row.kind == TypeOfKind::Alias || visible.is_none_or(|v| v.contains(&r.key()))
                })
                .map(|r| r.row.clone())
                .collect(),
            Err(err) => {
                failed = Some(err);
                Vec::new()
            }
        };
        let expanded = expand_types(written, inferred, &mut type_of);
        match failed {
            Some(err) => Err(err),
            None => Ok(expanded),
        }
    }

    /// The functions a call of `written` at `place` resolves to, where
    /// functions of that name in different places return types; `None`
    /// where every one counts.
    fn visible_functions(
        &mut self,
        place: Place<'_>,
        written: &str,
        family: &str,
    ) -> ctxgraph_core::Result<Option<HashSet<(PathBuf, String)>>> {
        let name = last_part(written);
        let returning: HashSet<(PathBuf, String)> = self
            .type_rows(name, family)?
            .iter()
            .filter(|r| r.row.kind == TypeOfKind::Returns)
            .filter(|r| same_tail(&r.row.qualified_name, written))
            .map(StoredTypeOf::key)
            .collect();
        if returning.len() < 2 {
            return Ok(None);
        }
        let qualifier = owner_part(written);
        for part in qualifier.into_iter().chain(scope_parts(place.scope)) {
            self.learn(part, family)?;
        }
        if self.candidates.get(name, family).is_none() {
            let found = self.definitions.candidates_named(name, family)?;
            self.candidates.insert(name, family, found);
        }
        let receiver = if qualifier.is_some() {
            Receiver::None
        } else {
            Receiver::NameOrMember
        };
        let needed = self
            .candidates
            .get(name, family)
            .is_some_and(|found| depends_on_imports(&EdgeKind::Calls, receiver, found, place.path));
        let imported = self.imported_for(place.path, needed, family)?;
        let imported = imported.and_then(|file| self.imports.closure(file));
        let known = |name: &str| self.known.get(name, family);
        let enclosing: Vec<&Qualifier> = scope_parts(place.scope).filter_map(known).collect();
        let candidates = self
            .candidates
            .get(name, family)
            .map_or(&[][..], Vec::as_slice);
        let site = ReferenceSite {
            path: place.path,
            line: place.line,
            scope: place.scope,
            kind: &EdgeKind::Calls,
            receiver,
            qualifier: qualifier.and_then(known),
            enclosing: &enclosing,
            types: &[],
            imported: imported.as_ref().map(|set| set as &dyn ImportedFiles),
        };
        Ok(match resolve_reference(&site, candidates, self.rules) {
            Resolution::Targets(nodes) => Some(
                nodes
                    .iter()
                    .map(|n| (n.path.clone(), n.qualified_name.clone()))
                    .collect(),
            ),
            _ => None,
        })
    }

    /// What a method `name` of any of `types` returns, a type's own method
    /// over one it inherits.
    fn method_returns(
        &mut self,
        types: &[String],
        name: &str,
        family: &str,
    ) -> ctxgraph_core::Result<Vec<String>> {
        let rows = self.type_rows(name, family)?;
        let mut returned = Vec::new();
        for written in types {
            let owners = self.owners(written, family)?;
            let declared = owners.iter().flatten().any(|owner| {
                rows.iter()
                    .any(|r| owner_part(&r.row.qualified_name) == Some(owner.as_str()))
            });
            if !declared && SAME_TYPE_METHODS.contains(&name) {
                push_new(&mut returned, vec![written.clone()]);
                continue;
            }
            for owner in owners {
                let found: Vec<String> = rows
                    .iter()
                    .filter(|r| r.row.kind == TypeOfKind::Returns)
                    .filter(|r| {
                        owner
                            .iter()
                            .any(|o| owner_part(&r.row.qualified_name) == Some(o))
                    })
                    .flat_map(|r| r.row.types.clone())
                    .collect();
                if !found.is_empty() {
                    push_new(&mut returned, found);
                    break;
                }
            }
        }
        Ok(self.expand_written(&returned, false, None, family)?.0)
    }

    /// The declared types of a field `name` of any of `types`, a type's
    /// own field over one it inherits.
    fn field_types(
        &mut self,
        types: &[String],
        name: &str,
        family: &str,
        depth: usize,
    ) -> ctxgraph_core::Result<Vec<String>> {
        self.load_bindings(name, family)?;
        let Some(named) = self.bindings.get(name, family) else {
            return Ok(Vec::new());
        };
        let fields: Vec<(PathBuf, Binding)> = named
            .fields
            .iter()
            .map(|&index| {
                let row = &named.rows[index];
                (row.path.clone(), row.binding.clone())
            })
            .collect();
        let mut found = Vec::new();
        for written in types {
            for owner in self.owners(written, family)? {
                let mut any = false;
                for (path, field) in &fields {
                    if owner.iter().any(|o| last_part(&field.scope) == o) {
                        any = true;
                        let (types, _) = self.binding_types_of(path, field, family, depth + 1)?;
                        push_new(&mut found, types);
                    }
                }
                if any {
                    break;
                }
            }
        }
        Ok(found)
    }

    /// The names a member of `written` may belong to: the type itself, then
    /// the types it inherits from.
    fn owners(&mut self, written: &str, family: &str) -> ctxgraph_core::Result<[Vec<String>; 2]> {
        let name = type_name(written);
        self.learn(name, family)?;
        let bases = self.known.get(name, family);
        let bases = bases.map_or_default(|known| known.bases.clone());
        Ok([vec![name.to_owned()], bases])
    }

    /// The innermost type enclosing `place`.
    fn enclosing_type(
        &mut self,
        place: Place<'_>,
        family: &str,
    ) -> ctxgraph_core::Result<Option<String>> {
        let parts: Vec<&str> = scope_parts(place.scope).collect();
        for part in parts.into_iter().rev() {
            self.learn(part, family)?;
            let known = self.known.get(part, family);
            if known.is_some_and(|k| k.definitions.iter().any(|d| d.kind == NodeKind::Type)) {
                return Ok(Some(part.to_owned()));
            }
        }
        Ok(None)
    }

    /// The aliases and functions named `name`; a function returning `Self`
    /// returns the type it belongs to.
    fn type_rows(
        &mut self,
        name: &str,
        family: &str,
    ) -> ctxgraph_core::Result<Arc<Vec<StoredTypeOf>>> {
        if let Some(rows) = self.type_of.get(name, family) {
            return Ok(Arc::clone(rows));
        }
        {
            let mut found = self.definitions.type_of(name, family)?;
            for row in &mut found {
                let owner = owner_part(&row.row.qualified_name).map(str::to_owned);
                if let Some(owner) = owner {
                    for written in &mut row.row.types {
                        if written == SELF_TYPE {
                            written.clone_from(&owner);
                        }
                    }
                }
            }
            let found = Arc::new(found);
            self.type_of.insert(name, family, Arc::clone(&found));
            Ok(found)
        }
    }

    /// The variable, parameter or field `object` names at `place`, if the
    /// project declares it, and its file.
    fn binding(
        &mut self,
        place: Place<'_>,
        object: &str,
        family: &str,
    ) -> ctxgraph_core::Result<Option<(PathBuf, Binding)>> {
        let name = object.strip_prefix(ENCLOSING_FIELD).unwrap_or(object);
        self.load_bindings(name, family)?;
        for part in scope_parts(place.scope) {
            self.learn(part, family)?;
        }
        let needed = self
            .bindings
            .get(name, family)
            .is_some_and(|named| named.top_level_outside(place.path));
        let file = self.imported_for(place.path, needed, family)?;
        let imported = file.and_then(|file| self.imports.closure(file));
        let known = |name: &str| self.known.get(name, family);
        let enclosing: Vec<&Qualifier> = scope_parts(place.scope).filter_map(known).collect();
        let site = ReferenceSite {
            path: place.path,
            line: place.line,
            scope: place.scope,
            kind: &EdgeKind::Calls,
            receiver: Receiver::Value,
            qualifier: None,
            enclosing: &enclosing,
            types: &[],
            imported: imported.as_ref().map(|set| set as &dyn ImportedFiles),
        };
        let Some(named) = self.bindings.get(name, family) else {
            return Ok(None);
        };
        let found = binding_for(named.seen_from(site.path, imported.as_ref()), object, &site);
        Ok(found.map(|(path, binding)| (path.to_owned(), binding.clone())))
    }

    /// Makes sure `bindings` has `name`.
    fn load_bindings(&mut self, name: &str, family: &str) -> ctxgraph_core::Result<()> {
        if self.bindings.get(name, family).is_none() {
            let found = self.definitions.bindings(name, family)?;
            let named = NamedBindings::new(found, &mut self.imports);
            self.bindings.insert(name, family, named);
        }
        Ok(())
    }

    /// Makes sure `known` has `name`.
    fn learn(&mut self, name: &str, family: &str) -> ctxgraph_core::Result<()> {
        if self.known.get(name, family).is_some() {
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
        self.known.insert(name, family, known);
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
    /// What resolving found, with the data version it was read at; this
    /// store's own writes clear it.
    resolved: Mutex<Option<(i64, ResolverCache)>>,
}

impl SqliteGraphStore {
    /// Every language is its own family until [`Self::with_language_families`].
    pub fn open(path: &Path, options: &StoreOptions) -> ctxgraph_core::Result<Self> {
        Ok(Self {
            conn: open_database(path, options)?,
            family_sql: "{file}.language".to_owned(),
            rules: ReferenceRules::default(),
            resolved: Mutex::new(None),
        })
    }

    /// A resolver that starts from what earlier ones found, while the
    /// database is unchanged: a path search resolves one node after another
    /// in the same files and names.
    fn resolver(&self) -> ctxgraph_core::Result<Resolver<'_, Self>> {
        let version = self.data_version()?;
        let cache = self
            .resolved
            .lock()
            .ok()
            .and_then(|mut kept| kept.take())
            .filter(|(at, _)| *at == version)
            .map_or_else(ResolverCache::default, |(_, cache)| cache);
        Ok(Resolver::with_cache(self, &self.rules, cache))
    }

    /// Keeps what `resolver` found for the next one.
    fn keep(&self, resolver: Resolver<'_, Self>) -> ctxgraph_core::Result<()> {
        let version = self.data_version()?;
        if let Ok(mut kept) = self.resolved.lock() {
            *kept = Some((version, resolver.into_cache()));
        }
        Ok(())
    }

    /// Changes when another connection commits to the database.
    fn data_version(&self) -> ctxgraph_core::Result<i64> {
        self.conn
            .query_row("PRAGMA data_version", [], |row| row.get(0))
            .map_err(storage_error)
    }

    /// Forgets what was read before this store's own write.
    fn written(&self) {
        if let Ok(mut kept) = self.resolved.lock() {
            *kept = None;
        }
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

    /// Those of `ids` that name a function or method declared without a
    /// body.
    pub fn declarations_among(&self, ids: &[NodeId]) -> ctxgraph_core::Result<HashSet<NodeId>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT declaration FROM nodes WHERE id = ?1")
            .map_err(storage_error)?;
        let mut found = HashSet::new();
        for id in ids {
            let declared: Option<bool> = stmt
                .query_row([&id.0], |row| row.get(0))
                .optional()
                .map_err(storage_error)?;
            if declared == Some(true) {
                found.insert(id.clone());
            }
        }
        Ok(found)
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
            "SELECT {NODE_COLUMNS}, {LOCAL_TO}, {IN_MODULE}, n.file_local, n.declaration
             FROM nodes n JOIN files f ON f.id = n.file_id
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
    /// The references `id` makes, each with its language family.
    fn references_of(&self, id: &NodeId) -> ctxgraph_core::Result<Vec<(StoredReference, String)>> {
        let sql = format!(
            "SELECT DISTINCT {}, {}
             FROM refs r JOIN files rf ON rf.id = r.file_id
             WHERE r.src = ?1
             ORDER BY r.name, r.kind, r.receiver, r.qualifier",
            StoredReference::COLUMNS,
            self.family("rf")
        );
        let mut stmt = self.conn.prepare_cached(&sql).map_err(storage_error)?;
        let rows = stmt
            .query_map([&id.0], |row| {
                Ok((
                    StoredReference::from_row(row, 0)?,
                    row.get(StoredReference::COLUMN_COUNT)?,
                ))
            })
            .map_err(storage_error)?;
        rows.collect::<Result<_, _>>().map_err(storage_error)
    }

    /// The calls of `id` whose callee no name tells, as unlinked references.
    fn dynamic_calls_of(&self, id: &NodeId) -> ctxgraph_core::Result<Vec<UnlinkedReference>> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT DISTINCT form, name, key, line FROM dynamic_calls WHERE src = ?1
                 ORDER BY line, name",
            )
            .map_err(storage_error)?;
        let rows = stmt
            .query_map([&id.0], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, u64>(3)?,
                ))
            })
            .map_err(storage_error)?;
        let mut found = Vec::new();
        for row in rows {
            let (form, name, key, line) = row.map_err(storage_error)?;
            let form = DynamicForm::from_name(&form)
                .ok_or_else(|| storage_error(format!("unknown dynamic call form {form}")))?;
            found.push(UnlinkedReference {
                name,
                kind: EdgeKind::Calls,
                line,
                why: Unlinked::Dynamic { form, key },
            });
        }
        Ok(found)
    }

    fn outgoing_references(
        &self,
        id: &NodeId,
    ) -> ctxgraph_core::Result<(Vec<Neighbor>, Vec<AmbiguousReference>)> {
        let references = self.references_of(id)?;
        let mut candidates: HashMap<(String, String), Vec<Candidate>> = HashMap::new();
        let mut resolver = self.resolver()?;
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
                Resolution::Unresolved => match resolver.through_field(&reference, &key.1)? {
                    Some(ThroughField::Targets(targets)) => {
                        for target in targets {
                            if target.id != *id
                                && seen.insert((target.id.0.clone(), kind.to_string()))
                            {
                                edges.push((field_edge(id, &target.id), target));
                            }
                        }
                    }
                    Some(ThroughField::Ambiguous(stored))
                        if seen.insert((key.0.clone(), kind.to_string())) =>
                    {
                        ambiguous.push(AmbiguousReference {
                            name: key.0.clone(),
                            kind: kind.clone(),
                            candidates: stored.len(),
                            reason: Ambiguity::TooManyStored,
                        });
                    }
                    Some(ThroughField::Ambiguous(_)) | None => {}
                },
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
        self.keep(resolver)?;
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
        let mut resolver = self.resolver()?;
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
        // Calls through the fields the target is stored in, named after
        // the field rather than the target.
        let calls = resolver.field_calls(&family)?;
        for field in calls.fields_holding(&target.name) {
            let rows = stmt
                .query_map(params![field, &family], |row| {
                    Ok((
                        node_from_row(row)?,
                        StoredReference::from_row(row, NODE_COLUMN_COUNT)?,
                    ))
                })
                .map_err(storage_error)?;
            for row in rows {
                let (source, reference) = row.map_err(storage_error)?;
                if source.id == target.id || reference.kind != EdgeKind::Calls {
                    continue;
                }
                let links_here = matches!(
                    resolver.through_field(&reference, &family)?,
                    Some(ThroughField::Targets(targets)) if targets.iter().any(|t| t.id == target.id)
                );
                if links_here && seen.insert((source.id.0.clone(), EdgeKind::Calls.to_string())) {
                    out.push((field_edge(&source.id, &target.id), source));
                }
            }
        }
        self.keep(resolver)?;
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

    /// The function each node is local to and the module it is a member of,
    /// by node id: [`LOCAL_TO`] and [`IN_MODULE`] for every node in one pass.
    fn containers(&self) -> ctxgraph_core::Result<Containers> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT e.dst, o.kind, o.qualified_name FROM edges e JOIN nodes o ON o.id = e.src
                 WHERE e.kind = 'contains' AND o.kind IN ('function', 'method', 'module')",
            )
            .map_err(storage_error)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(storage_error)?;
        let mut found = Containers::new();
        for row in rows {
            let (id, kind, container) = row.map_err(storage_error)?;
            let (local_to, in_module) = found.entry(id).or_default();
            let slot = if kind == "module" {
                in_module
            } else {
                local_to
            };
            slot.get_or_insert(container);
        }
        Ok(found)
    }

    /// Every import, by the importing file.
    fn all_imports(&self) -> ctxgraph_core::Result<HashMap<PathBuf, Vec<StoredReference>>> {
        let sql = format!(
            "SELECT {} FROM refs r JOIN files rf ON rf.id = r.file_id WHERE r.kind = '{IMPORTS}'",
            StoredReference::COLUMNS
        );
        let mut stmt = self.conn.prepare(&sql).map_err(storage_error)?;
        let rows = stmt
            .query_map([], |row| StoredReference::from_row(row, 0))
            .map_err(storage_error)?;
        let mut found: HashMap<PathBuf, Vec<StoredReference>> = HashMap::new();
        for row in rows {
            let import = row.map_err(storage_error)?;
            found
                .entry(PathBuf::from(&import.path))
                .or_default()
                .push(import);
        }
        Ok(found)
    }

    /// The stored registrations with their language family, of one family
    /// or all.
    fn stored_registrations(
        &self,
        family: Option<&str>,
    ) -> ctxgraph_core::Result<Vec<(StoredRegistration, String)>> {
        let family_sql = self.family("rf");
        let filter = if family.is_some() {
            format!("WHERE {family_sql} = ?1")
        } else {
            String::new()
        };
        let sql = format!(
            "SELECT {}, {family_sql} FROM registrations g JOIN files rf ON rf.id = g.file_id {filter}",
            StoredRegistration::COLUMNS
        );
        let mut stmt = self.conn.prepare_cached(&sql).map_err(storage_error)?;
        let read = |row: &Row<'_>| {
            Ok((
                StoredRegistration::from_row(row)?,
                row.get::<_, String>(StoredRegistration::COLUMN_COUNT)?,
            ))
        };
        let rows = match family {
            Some(family) => stmt.query_map([family], read),
            None => stmt.query_map([], read),
        }
        .map_err(storage_error)?;
        let mut found = Vec::new();
        for row in rows {
            if let (Some(registration), family) = row.map_err(storage_error)? {
                found.push((registration, family));
            }
        }
        Ok(found)
    }

    /// Arguments of calls of functions that store a parameter in a field,
    /// with their language family; only those of one callee, position and
    /// family when `of` names them.
    fn stored_call_arguments(
        &self,
        of: Option<(&str, u32, &str)>,
    ) -> ctxgraph_core::Result<Vec<(StoredCallArgument, String)>> {
        let family_sql = self.family("rf");
        let filter = if of.is_some() {
            format!("a.callee = ?1 AND a.idx = ?2 AND {family_sql} = ?3")
        } else {
            "a.callee IN (SELECT n.name FROM registrations g JOIN nodes n ON n.id = g.src
                          WHERE g.value_param IS NOT NULL)"
                .to_owned()
        };
        let sql = format!(
            "SELECT {}, {family_sql} FROM call_arguments a JOIN files rf ON rf.id = a.file_id
             WHERE {filter}",
            StoredCallArgument::COLUMNS
        );
        let mut stmt = self.conn.prepare_cached(&sql).map_err(storage_error)?;
        let read = |row: &Row<'_>| {
            Ok((
                StoredCallArgument::from_row(row)?,
                row.get::<_, String>(StoredCallArgument::COLUMN_COUNT)?,
            ))
        };
        let rows = match of {
            Some((callee, index, family)) => stmt.query_map(params![callee, index, family], read),
            None => stmt.query_map([], read),
        }
        .map_err(storage_error)?;
        let mut found = Vec::new();
        for row in rows {
            if let (Some(argument), family) = row.map_err(storage_error)? {
                found.push((argument, family));
            }
        }
        Ok(found)
    }

    /// Every registration, by language family.
    fn all_registrations(&self) -> ctxgraph_core::Result<HashMap<String, Vec<StoredRegistration>>> {
        let mut found: HashMap<String, Vec<StoredRegistration>> = HashMap::new();
        for (registration, family) in self.stored_registrations(None)? {
            found.entry(family).or_default().push(registration);
        }
        Ok(found)
    }

    /// The field slots matching `condition` on `value` in `family`.
    fn slots_where(
        &self,
        condition: &str,
        value: &str,
        family: &str,
    ) -> ctxgraph_core::Result<Vec<FieldSlot>> {
        let sql = format!(
            "SELECT {SLOT_COLUMNS} FROM field_slots s JOIN files sf ON sf.id = s.file_id
             WHERE {condition} AND {} = ?2 ORDER BY s.owner, s.idx",
            self.family("sf")
        );
        let mut stmt = self.conn.prepare_cached(&sql).map_err(storage_error)?;
        let rows = stmt
            .query_map(params![value, family], slot_from_row)
            .map_err(storage_error)?;
        rows.collect::<Result<_, _>>().map_err(storage_error)
    }

    /// Every field slot, by language family.
    fn all_slots(&self) -> ctxgraph_core::Result<HashMap<String, Vec<FieldSlot>>> {
        let sql = format!(
            "SELECT {SLOT_COLUMNS}, {} FROM field_slots s JOIN files sf ON sf.id = s.file_id",
            self.family("sf")
        );
        let mut stmt = self.conn.prepare(&sql).map_err(storage_error)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((slot_from_row(row)?, row.get::<_, String>(4)?))
            })
            .map_err(storage_error)?;
        let mut found: HashMap<String, Vec<FieldSlot>> = HashMap::new();
        for row in rows {
            let (slot, family) = row.map_err(storage_error)?;
            found.entry(family).or_default().push(slot);
        }
        Ok(found)
    }

    /// Every alias and return type, by name and language family.
    fn all_type_of(&self) -> ctxgraph_core::Result<HashMap<(String, String), Vec<StoredTypeOf>>> {
        let sql = format!(
            "SELECT t.kind, t.qualified_name, t.name, t.types, tf.path, {}
             FROM type_of t JOIN files tf ON tf.id = t.file_id",
            self.family("tf")
        );
        let mut stmt = self.conn.prepare(&sql).map_err(storage_error)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((type_of_from_row(row)?, row.get::<_, String>(5)?))
            })
            .map_err(storage_error)?;
        let mut found: HashMap<(String, String), Vec<StoredTypeOf>> = HashMap::new();
        for row in rows {
            let (row, family) = row.map_err(storage_error)?;
            found
                .entry((row.row.name.clone(), family))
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
                let family = row.get::<_, String>(StoredBinding::COLUMN_COUNT)?;
                Ok((StoredBinding::from_row(row)?, family))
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
            let mut containers = self.containers()?;
            let sql = format!(
                "SELECT {NODE_COLUMNS}, {}, n.file_local, n.declaration
                 FROM nodes n JOIN files f ON f.id = n.file_id
                 ORDER BY f.path, n.start_line, n.qualified_name",
                self.family("f")
            );
            let mut stmt = self.conn.prepare(&sql).map_err(storage_error)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        node_from_row(row)?,
                        row.get::<_, String>(NODE_COLUMN_COUNT)?,
                        row.get::<_, bool>(NODE_COLUMN_COUNT + 1)?,
                        row.get::<_, bool>(NODE_COLUMN_COUNT + 2)?,
                    ))
                })
                .map_err(storage_error)?;
            for row in rows {
                let (node, family, file_local, declaration) = row.map_err(storage_error)?;
                let (local_to, in_module) = containers.remove(&node.id.0).unwrap_or_default();
                let candidate = Candidate {
                    node,
                    local_to,
                    in_module,
                    file_local,
                    declaration,
                };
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
            imports: self.all_imports()?,
            registrations: self.all_registrations()?,
            call_arguments: {
                let mut by_callee: HashMap<(String, String, u32), Vec<StoredCallArgument>> =
                    HashMap::new();
                for (argument, family) in self.stored_call_arguments(None)? {
                    let key = (family, argument.call.name.clone(), argument.index);
                    by_callee.entry(key).or_default().push(argument);
                }
                by_callee
            },
            slots: self.all_slots()?,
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
            let resolution = match definitions.candidates.get(&key) {
                Some(found) => resolver.resolve(&reference, &key.1, found)?,
                None => Resolution::Unresolved,
            };
            match resolution {
                Resolution::Targets(targets) => visit(&reference.path, &reference.source, &targets),
                Resolution::Unresolved => {
                    if let Some(ThroughField::Targets(nodes)) =
                        resolver.through_field(&reference, &key.1)?
                    {
                        let targets: Vec<&Node> = nodes.iter().collect();
                        visit(&reference.path, &reference.source, &targets);
                    }
                }
                Resolution::Ambiguous { .. } => {}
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

/// A call through a function pointer stored in a field.
fn field_edge(from: &NodeId, to: &NodeId) -> Edge {
    Edge {
        origin: Some(FUNCTION_POINTER.to_owned()),
        ..inferred_edge(from, to, EdgeKind::Calls)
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
        self.written();
        let tx = self.conn.unchecked_transaction().map_err(storage_error)?;
        let path = path_text(&file.path);
        tx.execute("DELETE FROM files WHERE path = ?1", [&path])
            .map_err(storage_error)?;
        tx.execute(
            "INSERT INTO files (path, content_hash, language, extractor_version, kind, generated)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                path,
                file.content_hash,
                file.language,
                file.extractor_version,
                SOURCE_KIND,
                file.generated
            ],
        )
        .map_err(storage_error)?;
        insert_graph(&tx, tx.last_insert_rowid(), graph, false)?;
        tx.commit().map_err(storage_error)
    }

    fn remove_file(&self, path: &Path) -> ctxgraph_core::Result<()> {
        self.written();
        self.conn
            .execute("DELETE FROM files WHERE path = ?1", [path_text(path)])
            .map(|_| ())
            .map_err(storage_error)
    }

    fn file(&self, path: &Path) -> ctxgraph_core::Result<Option<FileRecord>> {
        self.conn
            .query_row(
                "SELECT path, content_hash, language, extractor_version, generated
                 FROM files WHERE path = ?1",
                [path_text(path)],
                |row| {
                    Ok(FileRecord {
                        path: PathBuf::from(row.get::<_, String>(0)?),
                        content_hash: row.get(1)?,
                        language: row.get(2)?,
                        extractor_version: row.get(3)?,
                        generated: row.get(4)?,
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
                 ORDER BY n.kind = 'file', f.generated, n.qualified_name, f.path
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

    fn fanout_neighbors(
        &self,
        id: &NodeId,
        max: usize,
    ) -> ctxgraph_core::Result<Vec<(Edge, Node)>> {
        // A path search asks this of every node it reaches; most call no
        // field at all, which one indexed query tells before any resolving.
        let fields: HashSet<String> = self
            .conn
            .prepare_cached(
                "SELECT DISTINCT r.name FROM refs r
                 WHERE r.src = ?1 AND r.kind = 'calls'
                   AND (EXISTS (SELECT 1 FROM registrations g WHERE g.field = r.name)
                        OR EXISTS (SELECT 1 FROM field_slots s WHERE s.name = r.name))",
            )
            .and_then(|mut stmt| {
                stmt.query_map([&id.0], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<_>>()
            })
            .map_err(storage_error)?;
        if fields.is_empty() {
            return Ok(Vec::new());
        }
        let mut resolver = self.resolver()?;
        let mut found = Vec::new();
        let mut seen = BTreeSet::new();
        for (reference, family) in self.references_of(id)? {
            if reference.kind != EdgeKind::Calls || !fields.contains(&reference.name) {
                continue;
            }
            let named = self.candidates(&reference.name, &family)?;
            if !matches!(
                resolver.resolve(&reference, &family, &named)?,
                Resolution::Unresolved
            ) {
                continue;
            }
            let Some(ThroughField::Ambiguous(stored)) =
                resolver.through_field(&reference, &family)?
            else {
                continue;
            };
            if stored.len() > max {
                continue;
            }
            let origin = format!(
                "{FUNCTION_POINTER}, one of {} functions stored in {}",
                stored.len(),
                reference.name
            );
            for target in stored {
                if target.id != *id && seen.insert(target.id.0.clone()) {
                    let edge = Edge {
                        origin: Some(origin.clone()),
                        ..inferred_edge(id, &target.id, EdgeKind::Calls)
                    };
                    found.push((edge, target));
                }
            }
        }
        self.keep(resolver)?;
        Ok(found)
    }

    fn unlinked_references(&self, id: &NodeId) -> ctxgraph_core::Result<Vec<UnlinkedReference>> {
        let mut resolver = self.resolver()?;
        let mut candidates: HashMap<(String, String), Vec<Candidate>> = HashMap::new();
        let mut found = Vec::new();
        let mut seen = BTreeSet::new();
        for (reference, family) in self.references_of(id)? {
            let key = (reference.name.clone(), family);
            if !candidates.contains_key(&key) {
                let named = self.candidates(&key.0, &key.1)?;
                candidates.insert(key.clone(), named);
            }
            let named = &candidates[&key];
            let why = match resolver.resolve(&reference, &key.1, named)? {
                Resolution::Targets(_) => continue,
                Resolution::Ambiguous { candidates, reason } => {
                    Unlinked::Ambiguous { candidates, reason }
                }
                Resolution::Unresolved => match resolver.through_field(&reference, &key.1)? {
                    Some(ThroughField::Targets(_)) => continue,
                    Some(ThroughField::Ambiguous(stored)) => Unlinked::Ambiguous {
                        candidates: stored.len(),
                        reason: Ambiguity::TooManyStored,
                    },
                    None => resolver.why_unresolved(&reference, &key.1, !named.is_empty())?,
                },
            };
            if seen.insert((
                reference.name.clone(),
                reference.kind.to_string(),
                reference.line,
            )) {
                found.push(UnlinkedReference {
                    name: reference.name,
                    kind: reference.kind,
                    line: reference.line,
                    why,
                });
            }
        }
        found.extend(self.dynamic_calls_of(id)?);
        found.sort_by_key(|r| r.line);
        self.keep(resolver)?;
        Ok(found)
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
                .then_with(|| a.0.span.start_line.cmp(&b.0.span.start_line))
                .then_with(|| a.0.id.cmp(&b.0.id))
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
        self.written();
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
        self.written();
        self.conn
            .execute(
                "DELETE FROM files WHERE path = ?1 AND kind = ?2",
                params![enrichment_path(enricher), ENRICHMENT_KIND],
            )
            .map(|_| ())
            .map_err(storage_error)
    }
}

/// Stores the field slots and registrations of `graph`.
fn insert_fields(
    tx: &rusqlite::Transaction<'_>,
    file_id: i64,
    graph: &FileGraph,
) -> ctxgraph_core::Result<()> {
    let mut insert_slot = tx
        .prepare_cached(
            "INSERT INTO field_slots (file_id, owner, idx, name, function_pointer)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .map_err(storage_error)?;
    for slot in &graph.field_slots {
        insert_slot
            .execute(params![
                file_id,
                slot.owner,
                slot.index,
                slot.name,
                slot.function_pointer
            ])
            .map_err(storage_error)?;
    }
    let mut insert_registration = tx
        .prepare_cached(
            "INSERT INTO registrations (file_id, src, line, struct_type, object, field, idx,
                                        value_name, value_qualifier, value_object, value_field,
                                        value_param)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        )
        .map_err(storage_error)?;
    for registration in &graph.registrations {
        let columns = StoredRegistration::columns_of(&registration.target, &registration.value);
        insert_registration
            .execute(params![
                file_id,
                registration.from.0,
                registration.line,
                columns.struct_type,
                columns.object,
                columns.field,
                columns.index,
                columns.value_name,
                columns.value_qualifier,
                columns.value_object,
                columns.value_field,
                columns.value_param,
            ])
            .map_err(storage_error)?;
    }
    let mut insert_argument = tx
        .prepare_cached(
            "INSERT INTO call_arguments (file_id, src, line, callee, receiver, qualifier, idx,
                                         value_name, value_qualifier, value_param)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )
        .map_err(storage_error)?;
    for argument in &graph.call_arguments {
        let (value_name, value_qualifier, value_param) = value_columns(&argument.value);
        insert_argument
            .execute(params![
                file_id,
                argument.call.from.0,
                argument.call.line,
                argument.call.name,
                argument.call.receiver.name(),
                argument.call.qualifier,
                argument.index,
                value_name,
                value_qualifier,
                value_param,
            ])
            .map_err(storage_error)?;
    }
    Ok(())
}

/// Stores the nodes of `graph`, as [`insert_graph`] does.
fn insert_nodes(
    tx: &rusqlite::Transaction<'_>,
    file_id: i64,
    graph: &FileGraph,
    own_paths: bool,
) -> ctxgraph_core::Result<()> {
    let mut insert_node = tx
        .prepare_cached(
            "INSERT INTO nodes (id, file_id, kind, name, qualified_name,
                                start_byte, end_byte, start_line, end_line, path,
                                file_local, declaration)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        )
        .map_err(storage_error)?;
    let file_local: HashSet<&NodeId> = graph.file_local.iter().collect();
    let declarations: HashSet<&NodeId> = graph.declarations.iter().collect();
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
                file_local.contains(&node.id),
                declarations.contains(&node.id),
            ])
            .map_err(storage_error)?;
    }
    Ok(())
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
    insert_nodes(tx, file_id, graph, own_paths)?;
    {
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
        let mut insert_dynamic = tx
            .prepare_cached(
                "INSERT INTO dynamic_calls (src, form, name, key, line, file_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )
            .map_err(storage_error)?;
        for call in &graph.dynamic_calls {
            insert_dynamic
                .execute(params![
                    call.from.0,
                    call.form.name(),
                    call.name,
                    call.key,
                    call.line,
                    file_id,
                ])
                .map_err(storage_error)?;
        }
        insert_fields(tx, file_id, graph)?;
        let mut insert_binding = tx
            .prepare_cached(
                "INSERT INTO bindings (file_id, scope, is_field, name, types, inferred, line)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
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
                    binding.line,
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

/// Reads [`NODE_COLUMNS`] followed by [`LOCAL_TO`], [`IN_MODULE`],
/// `file_local` and `declaration`.
fn candidate_from_row(row: &Row<'_>) -> rusqlite::Result<Candidate> {
    Ok(Candidate {
        node: node_from_row(row)?,
        local_to: row.get(NODE_COLUMN_COUNT)?,
        in_module: row.get(NODE_COLUMN_COUNT + 1)?,
        file_local: row.get(NODE_COLUMN_COUNT + 2)?,
        declaration: row.get(NODE_COLUMN_COUNT + 3)?,
    })
}

/// Paths are stored as text; non-UTF-8 bytes are replaced.
fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
