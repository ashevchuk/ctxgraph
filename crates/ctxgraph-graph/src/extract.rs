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
//! - `@local.type` with `@name`: a type name that means nothing outside the
//!   captured node (a C++ template parameter); references to it are dropped.
//! - `@local.file`: the definitions inside the captured node, unless it lies
//!   in a class body, are seen only
//!   in their own file and the files including it (C and C++ internal
//!   linkage).
//! - `@module.alias` with `@module.name` (and `@module.from`, the package
//!   it is imported from): a module imported under another name; a call on
//!   that name is a call on the module.
//! - `@shadow.name`: a variable or parameter; a call by its name alone later
//!   in its scope (see [`LanguageSpec::variable_scopes`]) means it and is
//!   kept as a call of a variable (a [`DynamicCall`]), a use dropped.
//! - `@dynamic.<form>` with `@name` (and `@dynamic.key`): a call whose callee
//!   no name tells, of the forms `variable`, `member` (`@name` the object)
//!   and `getattr` ([`DynamicForm`]); the key is kept when it is a string
//!   literal.
//! - `@name` may be qualified or carry type arguments; the qualifiers of a
//!   definition become its prefix.
//! - `@reference.<kind>` with `@name`: a use of a name. Kinds: `call`,
//!   `class`/`type`, `implementation`, `import`, `uses` (a function named
//!   without being called); anything else is custom.
//!
//! Other captures (such as `@doc`) are ignored.

mod fields;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use crate::retained::RetainedTrees;
use ctxgraph_core::graph::{
    ANY_EXTENSION, Binding, CALL_STEP, CallArgument, Confidence, DynamicCall, DynamicForm,
    ELEMENT_STEP, ENCLOSING_FIELD, Edge, EdgeKind, FileGraph, KEY_STEP, Node, NodeId, NodeKind,
    Receiver, Reference, RegisteredValue, Span, TypeOf, TypeOfKind, VALUE_STEP,
};
use ctxgraph_core::traits::Extractor;
use ctxgraph_core::{Error, Result};
use tree_sitter::{Language, Parser, Query, QueryCursor, QueryMatch, StreamingIterator};

/// Bumped whenever the extraction logic changes output for the same query.
const REVISION: u32 = 17;
/// How the built-in languages write the object a method runs on.
const ENCLOSING_OBJECTS: &[&str] = &["self", "this", "cls"];
/// Objects whose method is the parent's, not the enclosing type's own.
const PARENT_OBJECTS: &[&str] = &["super", "super()"];
/// Rust path segments that say nothing about what the path leads to.
const RELATIVE_PATHS: &[&str] = &["crate", "self", "super"];
/// Rust's name for the enclosing type.
const ENCLOSING_TYPE: &str = "Self";
/// C++'s namespace for it; nothing in it is the project's.
const STANDARD_LIBRARY: &str = "std";
const LOCAL_TYPE: &str = "local.type";
const LOCAL_FILE: &str = "local.file";
/// A C++ class body: `static` inside it makes a member, not internal linkage.
const CLASS_BODY: &str = "field_declaration_list";
const SHADOW_NAME: &str = "shadow.name";
const DYNAMIC: &str = "dynamic.";
const DYNAMIC_KEY: &str = "dynamic.key";
/// The longest object text kept for a call of a computed member.
const MAX_DYNAMIC_NAME: usize = 60;
const MODULE_ALIAS: &str = "module.alias";
const MODULE_NAME: &str = "module.name";
const MODULE_FROM: &str = "module.from";
const LOCAL_ALIAS: &str = "local.alias";
/// Captures of a variable, parameter or field and its type: `binding.name`
/// or `binding.field` (a field set through the enclosing object), with
/// `binding.type` (written) or `binding.value` (a constructor).
const BINDING: &str = "binding.";
const BINDING_NAME: &str = "binding.name";
const BINDING_FIELD: &str = "binding.field";
const BINDING_TYPE: &str = "binding.type";
const BINDING_VALUE: &str = "binding.value";
/// What a loop's variable (`@binding.name`) takes the elements of.
const BINDING_ELEMENT: &str = "binding.element";
/// The same for the first variable of a pair (`for (key, _) in map`).
const BINDING_KEY_OF: &str = "binding.key_of";
/// The same for the second variable of a pair (`for (_, value) in map`).
const BINDING_VALUE_OF: &str = "binding.value_of";
/// Captures of what a type alias stands for or a function returns:
/// `type_of.alias` (the alias's name) or `type_of.function` (the function's
/// name or declarator), with `type_of.type`.
const TYPE_OF: &str = "type_of.";
const TYPE_OF_ALIAS: &str = "type_of.alias";
const TYPE_OF_FUNCTION: &str = "type_of.function";
const TYPE_OF_TYPE: &str = "type_of.type";
/// Wrappers a returned value is taken out of before use: by `?`,
/// `unwrap` or `await`.
const RETURN_WRAPPERS: &[&str] = &["Result", "Option", "Promise"];
/// Type names kept per binding: `a::Map<b::Key, c::Value>` needs three.
const MAX_BINDING_TYPES: usize = 4;
/// What a declarator ends in: the declared name.
const DECLARED_NAMES: &[&str] = &["identifier", "field_identifier", "property_identifier"];
/// Nodes naming a type, in the type part of a declaration. The built-in
/// types (`str`, `string`) count: a value of one has no method of the
/// project.
const TYPE_NAMES: &[&str] = &[
    "type_identifier",
    "identifier",
    "primitive_type",
    "predefined_type",
];
/// Qualified names, taken whole up to their type arguments.
const QUALIFIED_NAMES: &[&str] = &[
    "qualified_identifier",
    "scoped_type_identifier",
    "scoped_identifier",
    "nested_type_identifier",
    "attribute",
    "member_expression",
];
/// Calls, with what they call as their `function`.
const CALLS: &[&str] = &["call_expression", "call"];
/// Expressions a call on which is made on what they wrap: `open()?.read()`.
const PASS_THROUGH: &[&str] = &[
    "try_expression",
    "await_expression",
    "non_null_expression",
    "parenthesized_expression",
];
/// Names of a called function, possibly qualified or with type arguments.
const CALLEE_NAMES: &[&str] = &[
    "identifier",
    "qualified_identifier",
    "scoped_identifier",
    "template_function",
    "generic_function",
];
/// Types with type arguments.
const GENERIC_TYPES: &[&str] = &[
    "template_type",
    "template_function",
    "generic_type",
    "subscript",
];
/// Declarator nodes around a declared name, at most: `&*name` in C++.
const MAX_DECLARATOR_DEPTH: usize = 4;
/// The type of what has no value, which no binding or return type needs.
const NO_VALUE: &str = "void";
/// Types written as what they hold with brackets: `Item[]`, `[Item]`.
const ARRAY_TYPES: &[&str] = &["array_type"];
/// Generic collections whose first type argument is what they hold.
const COLLECTIONS: &[&str] = &[
    "Vec",
    "VecDeque",
    "LinkedList",
    "HashSet",
    "BTreeSet",
    "BinaryHeap",
    "vector",
    "list",
    "deque",
    "set",
    "unordered_set",
    "multiset",
    "array",
    "span",
    "QList",
    "QVector",
    "QSet",
    "List",
    "Set",
    "FrozenSet",
    "frozenset",
    "Sequence",
    "MutableSequence",
    "Iterable",
    "Iterator",
    "Collection",
    "Array",
    "ReadonlyArray",
];
/// Generic maps, whose first type argument is the key and second the value.
const MAPS: &[&str] = &[
    "HashMap",
    "BTreeMap",
    "IndexMap",
    "map",
    "unordered_map",
    "multimap",
    "QMap",
    "QHash",
    "dict",
    "Dict",
    "Mapping",
    "MutableMapping",
    "DefaultDict",
    "defaultdict",
    "OrderedDict",
    "Map",
    "ReadonlyMap",
    "Record",
];
/// The function that pairs each element with its index (`enumerate(items)`),
/// kept as the method [`ctxgraph_core::graph::adapted_types`] knows.
const ENUMERATE: &str = "enumerate";
/// Type arguments.
const TYPE_ARGUMENTS: &[&str] = &["template_argument_list", "type_arguments", "type_parameter"];
/// Wrappers whose value is used as the value they hold: smart pointers and
/// optionals. The members of any other generic type are its own, not those
/// of its type arguments (`std::vector<Item>::begin`).
const TRANSPARENT_TYPES: &[&str] = &[
    "unique_ptr",
    "shared_ptr",
    "weak_ptr",
    "optional",
    "reference_wrapper",
    // Constructors of the smart pointers above.
    "make_unique",
    "make_shared",
    "QPointer",
    "QSharedPointer",
    "QScopedPointer",
    "QWeakPointer",
    "Box",
    "Rc",
    "Arc",
    "Ref",
    "RefMut",
    "Cow",
    "Pin",
    "Optional",
    "Union",
    "Readonly",
    "Partial",
    "Required",
];
/// Parts of a type that hold no type the value has.
const NOT_TYPES: &[&str] = &[
    "field_declaration_list",
    "enumerator_list",
    "decltype",
    "argument_list",
    "arguments",
];
/// Bodies of functions, classes and namespaces in C and C++.
const BODIES: &[&str] = &[
    "compound_statement",
    "field_declaration_list",
    "declaration_list",
];
/// Qt's macros around the name of a member of the object given next to it.
const MEMBER_MACROS: &[&str] = &["SIGNAL", "SLOT"];
/// Where a bare JavaScript package name leads.
const PACKAGES: &str = "node_modules";
/// Hex digits of the query hash in an extractor version.
const QUERY_HASH_DIGITS: usize = 12;

/// What the imports of a language name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Imports {
    /// Definitions, by name (Rust).
    Names,
    /// Files, as `<dir/file.h>` (C and C++).
    Include,
    /// Files without their extension, as `"./dir/file"`; other names are
    /// packages (JavaScript and TypeScript).
    Script,
    /// Files without their extension, as `dir.file` (Python).
    Dotted,
}

/// Returns the changed source, or `None` if nothing needs changing.
pub type Prepare = fn(&[u8]) -> Option<Vec<u8>>;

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
    /// What using a name alone says about its target.
    pub bare_receiver: Receiver,
    pub imports: Imports,
    /// Node kinds that bound the variables declared inside them; a variable
    /// with none of them around it shadows nothing.
    pub variable_scopes: &'static [&'static str],
    /// Rewrites what the grammar cannot read, keeping every byte offset.
    pub prepare: Option<Prepare>,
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
    /// Declared without a body.
    declaration: bool,
}

#[derive(Debug, Clone)]
struct ScopeCapture {
    name: String,
    range: (usize, usize),
}

/// Everything the query found in one file.
struct Captures {
    definitions: Vec<Captured>,
    scopes: Vec<ScopeCapture>,
    references: Vec<RefCapture>,
    bindings: Vec<BindingCapture>,
    type_of: Vec<TypeOfCapture>,
    /// Byte ranges whose definitions have internal linkage.
    file_local: Vec<(usize, usize)>,
    slots: Vec<ctxgraph_core::graph::FieldSlot>,
    registrations: Vec<fields::RegistrationCapture>,
}

/// What a file's matches record besides definitions and references by name.
#[derive(Default)]
struct Facts {
    file_local: Vec<(usize, usize)>,
    shadows: Vec<Shadow>,
    bindings: Vec<BindingCapture>,
    type_of: Vec<TypeOfCapture>,
    slots: Vec<ctxgraph_core::graph::FieldSlot>,
    registrations: Vec<fields::RegistrationCapture>,
    arguments: Vec<fields::ArgumentCapture>,
}

/// A variable or parameter and the range in which its name means it.
#[derive(Debug, Clone)]
struct Shadow {
    name: String,
    at: usize,
    scope: (usize, usize),
}

#[derive(Debug, Clone)]
struct TypeOfCapture {
    kind: TypeOfKind,
    name: String,
    /// Where the name starts, which is where its definition's name does.
    at: usize,
    types: Vec<String>,
}

#[derive(Debug, Clone)]
struct BindingCapture {
    name: String,
    /// Set through the enclosing object (`self.store = Store()`).
    through_enclosing: bool,
    types: Vec<String>,
    inferred: bool,
    at: usize,
    line: u64,
    /// Declared as a parameter.
    parameter: bool,
}

#[derive(Debug, Clone)]
struct RefCapture {
    kind: EdgeKind,
    name: String,
    receiver: Receiver,
    qualifier: Option<String>,
    name_range: (usize, usize),
    /// Byte range of the captured reference node.
    range: (usize, usize),
    line: u64,
    /// Set for a call whose callee no name tells: its form and literal key.
    dynamic: Option<(DynamicForm, Option<String>)>,
    /// The parser left an error beside the name (C++ `x.operator<<(v)` read
    /// as a call of `x`), so the name may not be what is called.
    misparsed: bool,
    /// Arguments of a call that may name functions, by position.
    arguments: Vec<(u32, RegisteredValue)>,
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
        let prepared = self.spec.prepare.and_then(|prepare| prepare(source));
        let source = prepared.as_deref().unwrap_or(source);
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
        let captured = self.capture(self.query()?, &tree, source);
        let declarations: Vec<(usize, usize)> = captured
            .definitions
            .iter()
            .filter(|d| d.declaration)
            .map(|d| d.range)
            .collect();
        let lines = tree.root_node().end_position().row as u64 + 1;
        self.retained.put(path, source, tree);
        let mut graph = Builder::new(
            path,
            self.spec.separator,
            captured.definitions,
            &captured.scopes,
        )
        .finish(
            source.len(),
            lines,
            captured.references,
            captured.bindings,
            captured.type_of,
        );
        graph.file_local = definitions_within(&graph.nodes, &captured.file_local);
        graph.declarations = definitions_within(&graph.nodes, &declarations);
        graph.field_slots = captured.slots;
        let file = graph.nodes[0].id.clone();
        graph.registrations = fields::owned(captured.registrations, &graph.nodes, &file);
        Ok(graph)
    }
}

impl QueryExtractor {
    fn capture(&self, query: &Query, tree: &tree_sitter::Tree, source: &[u8]) -> Captures {
        let names = query.capture_names();
        let source = Source::new(tree, source);
        let mut definitions: BTreeMap<(usize, usize), Captured> = BTreeMap::new();
        let mut scopes = Vec::new();
        let mut references: Vec<RefCapture> = Vec::new();
        let mut local_types = Vec::new();
        let mut aliases = Vec::new();
        let mut module_aliases = Vec::new();
        let mut facts = Facts::default();

        let mut cursor = QueryCursor::new();
        let mut matches = cursor.matches(query, tree.root_node(), source.bytes);
        while let Some(found) = matches.next() {
            if self.read_fact(found, names, &source, &mut facts, &mut references) {
                continue;
            }
            if let Some(local) = captured_node(found, names, MODULE_ALIAS) {
                module_aliases.extend(read_module_alias(found, names, local, &source));
                aliases.extend(read_imported_alias(found, names, local, &source));
                continue;
            }
            if let Some(alias) = read_alias(found, names, &source) {
                aliases.push(alias);
                continue;
            }
            let Some(found) = self.read_match(found, names, &source) else {
                continue;
            };
            if found.role == LOCAL_TYPE {
                local_types.push(found.scope(&source));
            } else if found.role.starts_with("scope.") {
                scopes.push(found.scope(&source));
            } else if let Some(kind) = found.role.strip_prefix("definition.") {
                let Some(captured) = self.definition(node_kind(kind), found, &source) else {
                    continue;
                };
                // One name can be captured by several patterns (a Rust
                // method is also a function); the more specific kind wins,
                // then the one that knows the scope written at the name.
                definitions
                    .entry(captured.name_range)
                    .and_modify(|kept| {
                        let rank = |c: &Captured| (specificity(&c.kind), c.prefix.is_some());
                        if rank(&captured) > rank(kept) {
                            *kept = captured.clone();
                        }
                    })
                    .or_insert(captured);
            } else if let Some(kind) = found.role.strip_prefix("reference.") {
                references.extend(self.reference(edge_kind(kind), &found, &source));
            }
        }
        let more_specific: HashSet<(usize, usize)> = references
            .iter()
            .filter(|r| r.kind != EdgeKind::References)
            .map(|r| r.name_range)
            .collect();
        references.retain(|r| {
            let redundant = r.kind == EdgeKind::References
                && (definitions.contains_key(&r.name_range)
                    || more_specific.contains(&r.name_range));
            let local = local_types
                .iter()
                .any(|t| t.name == r.name && contains(t.range, r.name_range));
            !redundant && !local
        });
        for reference in &mut references {
            expand_aliases(reference, &aliases, &module_aliases);
        }
        let mut arguments: HashMap<usize, Vec<(u32, RegisteredValue)>> = HashMap::new();
        for argument in facts.arguments {
            arguments
                .entry(argument.call)
                .or_default()
                .push((argument.index, argument.value));
        }
        for reference in &mut references {
            if reference.kind == EdgeKind::Calls
                && let Some(found) = arguments.remove(&reference.range.0)
            {
                reference.arguments = found;
            }
        }
        drop_shadowed(&mut references, &facts.shadows, &definitions);
        drop_type_parameters(&local_types, &mut facts.bindings, &mut facts.type_of);
        Captures {
            definitions: definitions.into_values().collect(),
            scopes,
            references,
            bindings: facts.bindings,
            type_of: facts.type_of,
            file_local: facts.file_local,
            slots: facts.slots,
            registrations: facts.registrations,
        }
    }

    /// Reads a match that records a fact about the file rather than a
    /// definition or reference by name; whether it was one.
    fn read_fact<'tree>(
        &self,
        found: &QueryMatch<'_, 'tree>,
        names: &[&str],
        source: &Source<'tree>,
        facts: &mut Facts,
        references: &mut Vec<RefCapture>,
    ) -> bool {
        if let Some(local) = captured_node(found, names, LOCAL_FILE) {
            facts.file_local.extend(file_level_range(local, source));
        } else if let Some(variable) = captured_node(found, names, SHADOW_NAME) {
            facts.shadows.extend(self.shadow(variable, source));
        } else if has_capture(found, names, BINDING) {
            facts.bindings.extend(self.binding(found, names, source));
        } else if has_capture(found, names, TYPE_OF) {
            facts.type_of.extend(read_type_of(found, names, source));
        } else if has_capture(found, names, DYNAMIC) {
            references.extend(read_dynamic_call(found, names, source));
        } else if has_capture(found, names, fields::SLOTS) {
            facts.slots.extend(fields::read_slots(found, names, source));
        } else if has_capture(found, names, fields::REGISTER) {
            let registrations = fields::read_registrations(self, found, names, source);
            facts.registrations.extend(registrations);
        } else if has_capture(found, names, fields::ARGUMENTS) {
            facts
                .arguments
                .extend(fields::read_arguments(found, names, source));
        } else {
            return false;
        }
        true
    }

    /// `variable` and its scope; `None` outside every scope. The variable
    /// is seen after its declaration, which holds its initializer
    /// (`let payload = payload();` calls the function).
    fn shadow<'tree>(
        &self,
        variable: tree_sitter::Node<'tree>,
        source: &Source<'tree>,
    ) -> Option<Shadow> {
        let is_scope =
            |node: tree_sitter::Node<'_>| self.spec.variable_scopes.contains(&node.kind());
        let declaration = source.parent(variable).filter(|parent| !is_scope(*parent));
        let mut node = variable;
        while let Some(parent) = source.parent(node) {
            if is_scope(parent) {
                return Some(Shadow {
                    name: source.text(variable),
                    at: declaration.unwrap_or(variable).end_byte(),
                    scope: (parent.start_byte(), parent.end_byte()),
                });
            }
            node = parent;
        }
        None
    }

    /// `None` for a match without a role or a name.
    fn read_match<'query, 'tree>(
        &self,
        found: &QueryMatch<'_, 'tree>,
        capture_names: &[&'query str],
        source: &Source<'tree>,
    ) -> Option<Match<'query, 'tree>> {
        let mut role = None;
        let mut name = None;
        let mut scopes = Vec::new();
        for capture in found.captures() {
            let capture_name = capture_names[capture.index as usize];
            match capture_name {
                "name" => name = Some(capture.node),
                "local.scope" => scopes.push(source.text(capture.node)),
                _ if capture_name.starts_with("definition.")
                    || capture_name.starts_with("reference.")
                    || capture_name.starts_with("scope.")
                    || capture_name == LOCAL_TYPE =>
                {
                    role = Some((capture_name, capture.node));
                }
                _ => {}
            }
        }
        let (role, node) = role?;
        let (qualifiers, name) = unqualified(name?, source)?;
        // An anonymous definition (C++ `enum : uint8_t { ... }`) has an
        // empty name: nothing can refer to it, and its id would be the
        // file's.
        if source.text(name).is_empty() {
            return None;
        }
        if scopes.is_empty() {
            scopes.clone_from(&qualifiers);
        }
        // Around a syntax error the parser can take half a statement for a
        // qualifier.
        let is_name = |scope: &String| !scope.contains(char::is_whitespace);
        if role.starts_with("definition.") && !scopes.iter().all(is_name) {
            return None;
        }
        Some(Match {
            role,
            node,
            name,
            prefix: (!scopes.is_empty()).then(|| scopes.join(self.spec.separator)),
        })
    }

    fn definition<'tree>(
        &self,
        kind: NodeKind,
        found: Match<'_, 'tree>,
        source: &Source<'tree>,
    ) -> Option<Captured> {
        let name = found.name;
        if type_specifier_without_body(name, source).is_some()
            || is_local_declarator(found.node, source)
        {
            return None;
        }
        let node = self.expand(found.node, source);
        Some(Captured {
            kind,
            name: definition_name(name, source),
            name_range: (name.start_byte(), name.end_byte()),
            range: (node.start_byte(), node.end_byte()),
            start_line: node.start_position().row as u64 + 1,
            end_line: node.end_position().row as u64 + 1,
            prefix: found.prefix,
            declaration: is_declaration(found.node, source),
        })
    }

    /// `None` if the name cannot refer to anything in the project.
    fn reference<'tree>(
        &self,
        kind: EdgeKind,
        found: &Match<'_, 'tree>,
        source: &Source<'tree>,
    ) -> Option<RefCapture> {
        let node = found.name;
        let meaningless = is_separate_token(node, source)
            || in_standard_library(node, source)
            || kind == EdgeKind::References && is_forward_declaration(node, source);
        let name = if kind == EdgeKind::Imports {
            import_stem(&source.text(node))
        } else {
            source.text(node)
        };
        if meaningless || name.is_empty() {
            return None;
        }
        let (receiver, qualifier) = match kind {
            EdgeKind::Calls | EdgeKind::References | EdgeKind::Inherits | EdgeKind::Uses => {
                self.written_on(node, source)
            }
            EdgeKind::Imports => match imported_file(&source.text(node), self.spec.imports) {
                Some(path) => (Receiver::File, Some(path)),
                None => (Receiver::None, use_path(node, source)),
            },
            _ => (Receiver::None, None),
        };
        Some(RefCapture {
            kind,
            receiver,
            qualifier,
            name,
            name_range: (node.start_byte(), node.end_byte()),
            range: (found.node.start_byte(), found.node.end_byte()),
            line: found.node.start_position().row as u64 + 1,
            dynamic: None,
            misparsed: has_error_child(found.node),
            arguments: Vec::new(),
        })
    }

    /// What `name` is used on, and what it is qualified with.
    fn written_on<'tree>(
        &self,
        name: tree_sitter::Node<'tree>,
        source: &Source<'tree>,
    ) -> (Receiver, Option<String>) {
        let parent = source.parent(name);
        match parent.map(|parent| parent.kind()) {
            Some("macro_invocation") => return (Receiver::Macro, None),
            Some("token_tree") => return self.written_on_among_tokens(name, source),
            Some("nested_type_identifier") => return (Receiver::None, None),
            _ => {}
        }
        if let Some(path) = parent
            .filter(|parent| parent.kind() == "scoped_identifier")
            .and_then(|parent| parent.child_by_field_name("path"))
        {
            return qualified_by(last_of_path(path).map(|node| source.text(node)));
        }
        if let Some(scopes) = qualifiers_above(name, source) {
            // `::write` names the global namespace, which holds no members.
            let receiver = if scopes.is_empty() {
                Receiver::Name
            } else {
                Receiver::None
            };
            return (receiver, scopes.into_iter().next());
        }
        let mut member = name;
        // `value.cast<int>()` wraps the name in a template node.
        while let Some(parent) = source.parent(member)
            && parent.start_byte() == name.start_byte()
        {
            member = parent;
        }
        let object = source
            .parent(member)
            .filter(|parent| self.spec.member_access.contains(&parent.kind()))
            .and_then(|access| access.named_child(0));
        let Some(object) = object else {
            let receiver = if is_in_member_macro(name, source) {
                Receiver::Value
            } else {
                self.spec.bare_receiver
            };
            return (receiver, None);
        };
        let receiver = self.member_of(&source.text(object));
        let on_value = matches!(receiver, Receiver::Value | Receiver::ValueOrModule);
        (
            receiver,
            on_value.then(|| self.object_path(object, source)).flatten(),
        )
    }

    /// The object of a call as names joined by `.`, the enclosing object
    /// spelled [`ENCLOSING_FIELD`] without its dot; `None` for anything but
    /// names and their members.
    fn object_path<'tree>(
        &self,
        object: tree_sitter::Node<'tree>,
        source: &Source<'tree>,
    ) -> Option<String> {
        let kind = object.kind();
        if PASS_THROUGH.contains(&kind) {
            return self.object_path(object.named_child(0)?, source);
        }
        if CALLS.contains(&kind) {
            let function = object.child_by_field_name("function")?;
            return Some(format!(
                "{}{CALL_STEP}",
                self.callee_path(function, source)?
            ));
        }
        if self.is_member_access(object) {
            let inner = object.named_child(0)?;
            let last = u32::try_from(object.named_child_count().checked_sub(1)?).ok()?;
            let member = object.named_child(last)?;
            if inner == member {
                return None;
            }
            let path = self.object_path(inner, source)?;
            let member = without_type_arguments(&source.text(member));
            return Some(format!("{path}.{member}"));
        }
        let text = source.text(object);
        if ENCLOSING_OBJECTS.contains(&text.as_str()) {
            return Some(ENCLOSING_FIELD.trim_end_matches('.').to_owned());
        }
        let is_name = matches!(object.kind(), "identifier" | "this" | "self");
        is_name.then_some(text)
    }

    /// What a call calls, as an object path without its last call step.
    fn callee_path<'tree>(
        &self,
        function: tree_sitter::Node<'tree>,
        source: &Source<'tree>,
    ) -> Option<String> {
        if self.is_member_access(function) {
            return self.object_path(function, source);
        }
        CALLEE_NAMES
            .contains(&function.kind())
            .then(|| without_type_arguments(&source.text(function)))
    }

    /// The object path of an initializer calling a method, given what it
    /// calls: `repo.find()` for `repo.find`.
    fn method_call_path<'tree>(
        &self,
        callee: tree_sitter::Node<'tree>,
        source: &Source<'tree>,
    ) -> Option<String> {
        let call = source
            .parent(callee)
            .filter(|parent| CALLS.contains(&parent.kind()))?;
        if self.is_member_access(callee) {
            self.object_path(call, source)
        } else {
            None
        }
    }

    /// The object path of an element of `collection`, which a loop goes
    /// over: `items.[]` for `&items` or `items.iter()`.
    /// The variable, parameter or field a match of the `binding.*` captures
    /// declares.
    fn binding<'tree>(
        &self,
        found: &QueryMatch<'_, 'tree>,
        names: &[&str],
        source: &Source<'tree>,
    ) -> Option<BindingCapture> {
        let method_call = |callee| self.method_call_path(callee, source);
        let element = |collection, step: &str| self.element_path(collection, step, source);
        read_binding(found, names, source, &method_call, &element)
    }

    /// The object path of the part `step` names of an element of
    /// `collection`, which a loop goes over: `items.[]` for `&items`,
    /// `map.values().[]`, `items.enumerate().[v]` for `enumerate(items)`.
    fn element_path<'tree>(
        &self,
        mut collection: tree_sitter::Node<'tree>,
        step: &str,
        source: &Source<'tree>,
    ) -> Option<String> {
        while collection.kind() == "reference_expression" {
            collection = collection.child_by_field_name("value")?;
        }
        let path = match enumerated(collection, source) {
            Some(inner) => format!(
                "{}.{ENUMERATE}{CALL_STEP}",
                self.object_path(inner, source)?
            ),
            None => self.object_path(collection, source)?,
        };
        Some(format!("{path}.{step}"))
    }

    fn is_member_access(&self, node: tree_sitter::Node<'_>) -> bool {
        self.spec.member_access.contains(&node.kind()) || node.kind() == "attribute"
    }

    fn member_of(&self, object: &str) -> Receiver {
        if ENCLOSING_OBJECTS.contains(&object) {
            Receiver::Enclosing
        } else if PARENT_OBJECTS.contains(&object) {
            Receiver::None
        } else {
            self.spec.member_receiver
        }
    }

    /// The same for a name in the unparsed arguments of a Rust macro.
    fn written_on_among_tokens<'tree>(
        &self,
        name: tree_sitter::Node<'tree>,
        source: &Source<'tree>,
    ) -> (Receiver, Option<String>) {
        let text = |node: Option<tree_sitter::Node<'tree>>| {
            node.map_or_else(String::new, |node| source.text(node))
        };
        if text(name.next_sibling()) == "!" {
            return (Receiver::Macro, None);
        }
        let before = name.prev_sibling();
        let object = before.and_then(|token| token.prev_sibling());
        match text(before).as_str() {
            "::" => qualified_by(
                object
                    .filter(tree_sitter::Node::is_named)
                    .map(|object| source.text(object)),
            ),
            "." => {
                let is_field = text(object.and_then(|object| object.prev_sibling())) == ".";
                let receiver = if is_field {
                    self.spec.member_receiver
                } else {
                    self.member_of(&text(object))
                };
                (receiver, None)
            }
            _ => (self.spec.bare_receiver, None),
        }
    }

    fn expand<'tree>(
        &self,
        node: tree_sitter::Node<'tree>,
        source: &Source<'tree>,
    ) -> tree_sitter::Node<'tree> {
        if self.spec.expand_to.is_empty() || self.spec.expand_to.contains(&node.kind()) {
            return node;
        }
        let mut current = node;
        while let Some(parent) = source.parent(current) {
            if self.spec.expand_to.contains(&parent.kind()) {
                return parent;
            }
            // What stands in a body is not what the body belongs to.
            if BODIES.contains(&parent.kind()) {
                return node;
            }
            current = parent;
        }
        node
    }
}

/// One match of a query, its captures sorted out.
struct Match<'query, 'tree> {
    /// The capture that says what was found, such as `definition.class`.
    role: &'query str,
    node: tree_sitter::Node<'tree>,
    /// The name itself, without qualifiers and type arguments.
    name: tree_sitter::Node<'tree>,
    /// The scope written at the name.
    prefix: Option<String>,
}

impl<'tree> Match<'_, 'tree> {
    fn scope(&self, source: &Source<'tree>) -> ScopeCapture {
        ScopeCapture {
            name: source.text(self.name),
            range: (self.node.start_byte(), self.node.end_byte()),
        }
    }
}

/// Splits a captured name such as `app::Box<T>::get` or `make<int>` into its
/// qualifiers, outermost first, and the node of the name itself.
fn unqualified<'tree>(
    name: tree_sitter::Node<'tree>,
    source: &Source<'tree>,
) -> Option<(Vec<String>, tree_sitter::Node<'tree>)> {
    let mut qualifiers = Vec::new();
    let mut node = name;
    while matches!(
        node.kind(),
        "qualified_identifier"
            | "template_function"
            | "template_method"
            | "template_type"
            | "generic_type"
    ) {
        if let Some(scope) = node.child_by_field_name("scope") {
            let template = scope.child_by_field_name("name");
            qualifiers.push(source.text(template.unwrap_or(scope)));
        }
        node = node.child_by_field_name("name")?;
    }
    Some((qualifiers, node))
}

/// The `class Foo` or `enum Foo` that `name` names, if it has no body: it
/// declares or uses the type defined elsewhere (C and C++).
fn type_specifier_without_body<'tree>(
    name: tree_sitter::Node<'tree>,
    source: &Source<'tree>,
) -> Option<tree_sitter::Node<'tree>> {
    source.parent(name).filter(|specifier| {
        matches!(
            specifier.kind(),
            "class_specifier" | "struct_specifier" | "union_specifier" | "enum_specifier"
        ) && specifier.child_by_field_name("body").is_none()
    })
}

/// Whether a C or C++ function declarator stands inside a function body. The
/// grammar reads the variable in `Database db(path);` as a function.
fn is_local_declarator<'tree>(node: tree_sitter::Node<'tree>, source: &Source<'tree>) -> bool {
    if node.kind() != "function_declarator" {
        return false;
    }
    let mut inner = node;
    while let Some(parent) = source.parent(inner) {
        match parent.kind() {
            "compound_statement" | "case_statement" | "argument_list" => return true,
            "function_definition" | "field_declaration_list" | "declaration_list" => return false,
            _ => inner = parent,
        }
    }
    false
}

/// Whether `name` is declared by a statement of its own (`class Foo;`), as
/// opposed to used as the type of something (`struct Foo *next`).
fn is_forward_declaration<'tree>(name: tree_sitter::Node<'tree>, source: &Source<'tree>) -> bool {
    type_specifier_without_body(name, source).is_some_and(|specifier| {
        source
            .parent(specifier)
            .and_then(|parent| parent.child_by_field_name("type"))
            != Some(specifier)
    })
}

/// The C++ qualifiers written before `name`, innermost first; `None` for a
/// name alone.
fn qualifiers_above<'tree>(
    name: tree_sitter::Node<'tree>,
    source: &Source<'tree>,
) -> Option<Vec<String>> {
    let mut node = name;
    let mut qualifiers = None;
    while let Some(parent) = source.parent(node)
        && matches!(
            parent.kind(),
            "qualified_identifier" | "template_type" | "template_function"
        )
        && parent.child_by_field_name("name") == Some(node)
    {
        if parent.kind() == "qualified_identifier" {
            let scopes: &mut Vec<String> = qualifiers.get_or_insert_default();
            if let Some(scope) = parent.child_by_field_name("scope") {
                let template = scope.child_by_field_name("name");
                scopes.push(source.text(template.unwrap_or(scope)));
            }
        }
        node = parent;
    }
    qualifiers
}

/// Whether the outermost qualifier of `name` is C++'s `std`.
fn in_standard_library<'tree>(name: tree_sitter::Node<'tree>, source: &Source<'tree>) -> bool {
    qualifiers_above(name, source)
        .and_then(|scopes| scopes.into_iter().next_back())
        .is_some_and(|outermost| outermost == STANDARD_LIBRARY)
}

/// `tok` for what `lib.tok.read()` is called on; `None` for something
/// without a name, such as the result of a call.
fn name_of_object(object: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    match object.kind() {
        "identifier" => Some(object),
        "member_expression" => object.child_by_field_name("property"),
        "attribute" => object.child_by_field_name("attribute"),
        _ => None,
    }
}

/// Whether the call of `name` is what `SIGNAL(name(int))` is given.
/// The byte range of `node` unless a class body encloses it. Other
/// enclosing nodes do not matter: C has no nested functions, and a
/// preprocessor conditional inside a function body often leaves the rest of
/// the file parsed as nested in that body.
fn file_level_range<'tree>(
    node: tree_sitter::Node<'tree>,
    source: &Source<'tree>,
) -> Option<(usize, usize)> {
    let mut current = node;
    while let Some(parent) = source.parent(current) {
        if parent.kind() == CLASS_BODY {
            return None;
        }
        current = parent;
    }
    Some((node.start_byte(), node.end_byte()))
}

fn is_in_member_macro<'tree>(name: tree_sitter::Node<'tree>, source: &Source<'tree>) -> bool {
    source
        .parent(name)
        .filter(|call| call.kind() == "call_expression")
        .and_then(|call| source.parent(call))
        .filter(|arguments| arguments.kind() == "argument_list")
        .and_then(|arguments| source.parent(arguments))
        .and_then(|call| call.child_by_field_name("function"))
        .is_some_and(|function| MEMBER_MACROS.contains(&source.text(function).as_str()))
}

/// What the name in a Rust `use` is qualified with.
fn use_path<'tree>(name: tree_sitter::Node<'tree>, source: &Source<'tree>) -> Option<String> {
    let mut path = source.parent(name)?;
    if path.kind() == "use_list" {
        path = source.parent(path)?;
    }
    let last = last_of_path(path.child_by_field_name("path")?)?;
    qualified_by(Some(source.text(last))).1
}

/// The path of the file an import names, for [`Receiver::File`].
fn imported_file(raw: &str, imports: Imports) -> Option<String> {
    let path = raw.trim_matches(|c| matches!(c, '"' | '\'' | '`' | '<' | '>'));
    let without_extension = match path.rsplit_once('.') {
        Some((stem, extension)) if SOURCE_EXTENSIONS.contains(&extension) => stem,
        _ => path,
    };
    match imports {
        Imports::Names => None,
        Imports::Include => Some(path.to_owned()),
        Imports::Dotted => Some(format!("{}{ANY_EXTENSION}", path.replace('.', "/"))),
        Imports::Script if path.contains('/') => {
            // `@app/lib/tok` starts with an alias the project configures.
            let in_project = match without_extension.split_once('/') {
                Some((alias, rest)) if alias.starts_with(['@', '~']) => rest,
                _ => without_extension,
            };
            Some(format!("{in_project}{ANY_EXTENSION}"))
        }
        Imports::Script => Some(format!("{PACKAGES}/{path}{ANY_EXTENSION}")),
    }
}

/// `var local = object.property`, or the same by destructuring.
struct Alias {
    local: String,
    property: String,
    object: String,
    /// The function it is declared in, or the whole file.
    range: (usize, usize),
}

fn read_alias<'tree>(
    found: &QueryMatch<'_, 'tree>,
    capture_names: &[&str],
    source: &Source<'tree>,
) -> Option<Alias> {
    let captured = |wanted: &str| {
        found
            .captures()
            .iter()
            .find(|capture| capture_names[capture.index as usize] == wanted)
            .map(|capture| capture.node)
    };
    let declaration = captured(LOCAL_ALIAS)?;
    let local = captured("name")?;
    Some(Alias {
        local: source.text(local),
        property: source.text(captured("alias.property").unwrap_or(local)),
        object: source.text(name_of_object(captured("alias.object")?)?),
        range: declared_in(declaration, source),
    })
}

/// The function `declaration` is in, or the whole file.
fn declared_in<'tree>(
    declaration: tree_sitter::Node<'tree>,
    source: &Source<'tree>,
) -> (usize, usize) {
    let mut scope = declaration;
    while let Some(parent) = source.parent(scope) {
        scope = parent;
        if scope.kind().contains("function") || scope.kind() == "method_definition" {
            break;
        }
    }
    (scope.start_byte(), scope.end_byte())
}

/// A module imported under another name: `e2e` for `security_e2e`.
#[derive(Debug, Clone)]
struct ModuleAlias {
    local: String,
    module: String,
    range: (usize, usize),
}

fn read_module_alias<'tree>(
    found: &QueryMatch<'_, 'tree>,
    names: &[&str],
    local: tree_sitter::Node<'tree>,
    source: &Source<'tree>,
) -> Option<ModuleAlias> {
    let name = source.text(captured_node(found, names, MODULE_NAME)?);
    let module = match captured_node(found, names, MODULE_FROM) {
        Some(package) => format!("{}.{name}", source.text(package)),
        None => name,
    };
    Some(ModuleAlias {
        local: source.text(local),
        module,
        range: declared_in(local, source),
    })
}

/// What `from pkg import name as local` makes `local()` call: `name` in
/// `pkg`, whether a function or a module.
fn read_imported_alias<'tree>(
    found: &QueryMatch<'_, 'tree>,
    names: &[&str],
    local: tree_sitter::Node<'tree>,
    source: &Source<'tree>,
) -> Option<Alias> {
    let package = captured_node(found, names, MODULE_FROM)?;
    Some(Alias {
        local: source.text(local),
        property: source.text(captured_node(found, names, MODULE_NAME)?),
        object: source.text(package),
        range: declared_in(local, source),
    })
}

/// Turns a call on a module's other name into a call on the module.
fn expand_module_alias(call: &mut RefCapture, aliases: &[ModuleAlias]) {
    if call.receiver != Receiver::ValueOrModule {
        return;
    }
    let Some(qualifier) = &call.qualifier else {
        return;
    };
    let (head, rest) = match qualifier.split_once('.') {
        Some((head, rest)) => (head, Some(rest)),
        None => (qualifier.as_str(), None),
    };
    let alias = aliases
        .iter()
        .filter(|alias| alias.local == head && contains(alias.range, call.name_range))
        .min_by_key(|alias| alias.range.1 - alias.range.0);
    if let Some(alias) = alias {
        call.qualifier = Some(match rest {
            Some(rest) => format!("{}.{rest}", alias.module),
            None => alias.module.clone(),
        });
    }
}

/// A variable, parameter or field and its types, from a match of the
/// `binding.*` captures; `None` where nothing names a type.
/// `method_call` gives the object path of an initializer calling a method,
/// `element` that of an element of what a loop goes over.
fn read_binding<'tree>(
    found: &QueryMatch<'_, 'tree>,
    capture_names: &[&str],
    source: &Source<'tree>,
    method_call: &dyn Fn(tree_sitter::Node<'tree>) -> Option<String>,
    element: &dyn Fn(tree_sitter::Node<'tree>, &str) -> Option<String>,
) -> Option<BindingCapture> {
    let captured = |wanted: &str| {
        found
            .captures()
            .iter()
            .find(|capture| capture_names[capture.index as usize] == wanted)
            .map(|capture| capture.node)
    };
    let (name, through_enclosing) = match captured(BINDING_FIELD) {
        Some(field) => (field, true),
        None => (declared_name(captured(BINDING_NAME)?, source)?, false),
    };
    let held = [
        (BINDING_ELEMENT, ELEMENT_STEP),
        (BINDING_KEY_OF, KEY_STEP),
        (BINDING_VALUE_OF, VALUE_STEP),
    ]
    .into_iter()
    .find_map(|(capture, step)| Some((captured(capture)?, step)))
    .filter(|_| captured(BINDING_TYPE).is_none());
    if let Some((collection, step)) = held {
        return Some(BindingCapture {
            name: source.text(name),
            through_enclosing,
            types: vec![element(collection, step)?],
            inferred: true,
            at: name.start_byte(),
            line: line_of(name),
            parameter: false,
        });
    }
    let (written, inferred) = match captured(BINDING_TYPE) {
        Some(written) => (written, false),
        None => (captured(BINDING_VALUE)?, true),
    };
    let mut types = Vec::new();
    match method_call(written).filter(|_| inferred) {
        Some(path) => types.push(path),
        None => type_names(written, source, &[], &mut types),
    }
    types.retain(|name| name != ENCLOSING_TYPE);
    types.truncate(MAX_BINDING_TYPES);
    (!types.is_empty()).then(|| BindingCapture {
        name: source.text(name),
        through_enclosing,
        types,
        inferred,
        at: name.start_byte(),
        line: line_of(name),
        parameter: is_parameter(name, source),
    })
}

/// Whether `name` is declared by a parameter: one of the few nodes around
/// it, between the name and the parameter list, is one.
fn is_parameter<'tree>(name: tree_sitter::Node<'tree>, source: &Source<'tree>) -> bool {
    let mut node = name;
    for _ in 0..MAX_DECLARATOR_DEPTH {
        let Some(parent) = source.parent(node) else {
            return false;
        };
        if parent.kind().contains("parameter") {
            return true;
        }
        node = parent;
    }
    false
}

/// The scopes and names of locals declared more than once in one function,
/// whose calls may mean different types on different lines.
fn declared_more_than_once(bindings: &[Binding]) -> HashSet<(&str, &str)> {
    let mut seen = HashSet::new();
    bindings
        .iter()
        .filter(|binding| !binding.is_field)
        .map(|binding| (binding.scope.as_str(), binding.name.as_str()))
        .filter(|local| !seen.insert(*local))
        .collect()
}

/// The line `node` starts on, from 1.
fn line_of(node: tree_sitter::Node<'_>) -> u64 {
    node.start_position().row as u64 + 1
}

/// Leaves out the type parameters in scope, which say nothing about a type,
/// and what is left without a type.
fn drop_type_parameters(
    parameters: &[ScopeCapture],
    bindings: &mut Vec<BindingCapture>,
    type_of: &mut Vec<TypeOfCapture>,
) {
    let is_parameter = |name: &String, at: usize| {
        let held = name.trim_start_matches(ELEMENT_STEP);
        parameters
            .iter()
            .any(|t| t.name == held && contains(t.range, (at, at)))
    };
    for binding in bindings.iter_mut() {
        let at = binding.at;
        binding.types.retain(|name| !is_parameter(name, at));
    }
    bindings.retain(|binding| !binding.types.is_empty());
    // A written type over the initializer of the same declaration.
    let written: HashSet<usize> = bindings
        .iter()
        .filter(|b| !b.inferred)
        .map(|b| b.at)
        .collect();
    bindings.retain(|b| !b.inferred || !written.contains(&b.at));
    for row in type_of.iter_mut() {
        let at = row.at;
        row.types.retain(|name| !is_parameter(name, at));
    }
    type_of.retain(|row| !row.types.is_empty());
}

/// What an alias stands for or a function returns, from a match of the
/// `type_of.*` captures.
fn read_type_of<'tree>(
    found: &QueryMatch<'_, 'tree>,
    capture_names: &[&str],
    source: &Source<'tree>,
) -> Option<TypeOfCapture> {
    let captured = |wanted: &str| {
        found
            .captures()
            .iter()
            .find(|capture| capture_names[capture.index as usize] == wanted)
            .map(|capture| capture.node)
    };
    let written = captured(TYPE_OF_TYPE)?;
    let mut types = Vec::new();
    let (kind, name) = if let Some(alias) = captured(TYPE_OF_ALIAS) {
        type_names(written, source, &[], &mut types);
        (TypeOfKind::Alias, aliased_name(alias)?)
    } else {
        type_names(written, source, RETURN_WRAPPERS, &mut types);
        (
            TypeOfKind::Returns,
            function_name(captured(TYPE_OF_FUNCTION)?, source)?,
        )
    };
    // `Self` is kept: the store knows which type a function belongs to.
    types.truncate(MAX_BINDING_TYPES);
    (!types.is_empty()).then(|| TypeOfCapture {
        kind,
        name: source.text(name),
        at: name.start_byte(),
        types,
    })
}

/// The name a `typedef` declarator gives: `Ptr` in `*Ptr`.
fn aliased_name(mut node: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    loop {
        match node.kind() {
            "type_identifier" | "identifier" => return Some(node),
            "function_declarator" => return None,
            _ => {}
        }
        node = node
            .child_by_field_name("declarator")
            .or_else(|| node.named_child(0))?;
    }
}

/// The name of the function a declarator declares, without its
/// qualifiers: `make` in `*app::make()`. A function declarator inside a
/// function body declares a variable.
fn function_name<'tree>(
    mut node: tree_sitter::Node<'tree>,
    source: &Source<'tree>,
) -> Option<tree_sitter::Node<'tree>> {
    if DECLARED_NAMES.contains(&node.kind()) {
        return Some(node);
    }
    while node.kind() != "function_declarator" {
        node = node
            .child_by_field_name("declarator")
            .or_else(|| node.named_child(0))?;
    }
    if is_local_declarator(node, source) {
        return None;
    }
    let mut name = node.child_by_field_name("declarator")?;
    while name.kind() == "qualified_identifier" {
        name = name.child_by_field_name("name")?;
    }
    DECLARED_NAMES.contains(&name.kind()).then_some(name)
}

/// The name a declarator declares: `p` in `*p`, `&p` or `p = 0`. A function
/// declarator declares no variable, unless it stands in a function body.
fn declared_name<'tree>(
    mut node: tree_sitter::Node<'tree>,
    source: &Source<'tree>,
) -> Option<tree_sitter::Node<'tree>> {
    loop {
        if DECLARED_NAMES.contains(&node.kind()) {
            return Some(node);
        }
        if node.kind() == "function_declarator" && !is_local_declarator(node, source) {
            return None;
        }
        node = node
            .child_by_field_name("declarator")
            .or_else(|| node.named_child(0))?;
    }
}

/// Appends the type names in `node`, outermost first, without repeats.
/// Wrappers in `transparent` count as what they hold, as
/// [`TRANSPARENT_TYPES`] do.
fn type_names<'tree>(
    node: tree_sitter::Node<'tree>,
    source: &Source<'tree>,
    transparent: &[&str],
    out: &mut Vec<String>,
) {
    let kind = node.kind();
    if NOT_TYPES.contains(&kind) {
        return;
    }
    if TYPE_NAMES.contains(&kind) {
        let name = source.text(node);
        if name != NO_VALUE {
            push_new(out, name);
        }
        return;
    }
    if ARRAY_TYPES.contains(&kind) {
        if let Some(element) = node
            .child_by_field_name("element")
            .or_else(|| node.named_child(0))
        {
            push_held(element, ELEMENT_STEP, source, transparent, out);
        }
        return;
    }
    if GENERIC_TYPES.contains(&kind) || QUALIFIED_NAMES.contains(&kind) {
        let text = source.text(node);
        let head: String = text
            .split(['<', '['])
            .next()
            .unwrap_or_default()
            .split_whitespace()
            .collect();
        let arguments = type_arguments(node);
        let last = head.rsplit([':', '.']).next().unwrap_or_default();
        // `Result<Store, Error>` gives a `Store`, `Union[A, B]` either.
        let wrapped = if transparent.contains(&last) {
            &arguments[..arguments.len().min(1)]
        } else if TRANSPARENT_TYPES.contains(&last) {
            &arguments[..]
        } else {
            &[]
        };
        if wrapped.is_empty() {
            let collection_of = arguments
                .first()
                .copied()
                .filter(|_| COLLECTIONS.contains(&last));
            let map_of = MAPS.contains(&last).then(|| arguments.get(..2)).flatten();
            push_new(out, head);
            if let Some(element) = collection_of {
                push_held(element, ELEMENT_STEP, source, transparent, out);
            }
            if let Some(&[key, value]) = map_of {
                push_held(key, KEY_STEP, source, transparent, out);
                push_held(value, VALUE_STEP, source, transparent, out);
            }
        }
        for &argument in wrapped {
            type_names(argument, source, transparent, out);
        }
        return;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        type_names(child, source, transparent, out);
    }
}

/// What `enumerate(items)` enumerates.
fn enumerated<'tree>(
    call: tree_sitter::Node<'tree>,
    source: &Source<'tree>,
) -> Option<tree_sitter::Node<'tree>> {
    if !CALLS.contains(&call.kind()) {
        return None;
    }
    let function = call.child_by_field_name("function")?;
    if source.text(function) != ENUMERATE {
        return None;
    }
    call.child_by_field_name("arguments")?.named_child(0)
}

/// The types of `held` as the part `step` names of what a collection
/// holds: `[]Item`, `[v]Item`.
fn push_held<'tree>(
    held: tree_sitter::Node<'tree>,
    step: &str,
    source: &Source<'tree>,
    transparent: &[&str],
    out: &mut Vec<String>,
) {
    let mut names = Vec::new();
    type_names(held, source, transparent, &mut names);
    for name in names {
        push_new(out, format!("{step}{name}"));
    }
}

/// `make` for `make<T>` or `make::<T>`, without whitespace.
fn without_type_arguments(text: &str) -> String {
    let name = text.split('<').next().unwrap_or_default();
    let name: String = name.split_whitespace().collect();
    name.trim_end_matches(':').to_owned()
}

fn push_new(out: &mut Vec<String>, name: String) {
    if !name.is_empty() && !out.contains(&name) {
        out.push(name);
    }
}

/// The type arguments of a generic type, possibly qualified
/// (`std::unique_ptr<Store>`) or written as a subscript (`Optional[Store]`).
fn type_arguments(node: tree_sitter::Node<'_>) -> Vec<tree_sitter::Node<'_>> {
    if node.kind() == "subscript" {
        let mut cursor = node.walk();
        return node
            .children_by_field_name("subscript", &mut cursor)
            .collect();
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if TYPE_ARGUMENTS.contains(&child.kind()) {
            let mut cursor = child.walk();
            return child.named_children(&mut cursor).collect();
        }
        if GENERIC_TYPES.contains(&child.kind()) || QUALIFIED_NAMES.contains(&child.kind()) {
            let inner = type_arguments(child);
            if !inner.is_empty() {
                return inner;
            }
        }
    }
    Vec::new()
}

/// Turns a call through an alias or a module's other name into a call of
/// what it stands for.
fn expand_aliases(call: &mut RefCapture, aliases: &[Alias], module_aliases: &[ModuleAlias]) {
    if call.kind == EdgeKind::Calls && call.receiver == Receiver::Name {
        expand_alias(call, aliases);
    }
    expand_module_alias(call, module_aliases);
}

/// Turns the call of an alias into a call of what the innermost one around
/// it stands for.
fn expand_alias(call: &mut RefCapture, aliases: &[Alias]) {
    let alias = aliases
        .iter()
        .filter(|alias| alias.local == call.name && contains(alias.range, call.name_range))
        .min_by_key(|alias| alias.range.1 - alias.range.0);
    if let Some(alias) = alias {
        call.name.clone_from(&alias.property);
        call.receiver = Receiver::ValueOrModule;
        call.qualifier = Some(alias.object.clone());
    }
}

/// The last name in a Rust path: `graph` in `crate::graph`, `Vec` in
/// `Vec::<u8>`; `None` for one without a name, such as `<T as Trait>`.
fn last_of_path(path: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    let mut node = path;
    loop {
        node = match node.kind() {
            "scoped_identifier" | "scoped_type_identifier" => node.child_by_field_name("name")?,
            "generic_type" => node.child_by_field_name("type")?,
            "identifier" | "type_identifier" | "crate" | "self" | "super" => return Some(node),
            _ => return None,
        };
    }
}

/// What a name behind the Rust path segment `segment` is used on.
fn qualified_by(segment: Option<String>) -> (Receiver, Option<String>) {
    match segment {
        Some(segment) if segment == ENCLOSING_TYPE => (Receiver::Enclosing, None),
        Some(segment) if RELATIVE_PATHS.contains(&segment.as_str()) => (Receiver::None, None),
        qualifier => (Receiver::None, qualifier),
    }
}

/// The name a definition gets: its text, without the parameters that the
/// grammar makes part of a conversion operator (`operator bool() const`).
fn definition_name<'tree>(name: tree_sitter::Node<'tree>, source: &Source<'tree>) -> String {
    let full = source.text(name);
    if name.kind() != "operator_cast" {
        return full;
    }
    full.split('(').next().unwrap_or_default().trim().to_owned()
}

/// Whether `name` among the unparsed arguments of a macro is followed by
/// something other than its own arguments: query anchors skip punctuation,
/// so `a, (b)` matches like `a(b)`.
fn is_separate_token<'tree>(name: tree_sitter::Node<'tree>, source: &Source<'tree>) -> bool {
    source
        .parent(name)
        .is_some_and(|parent| parent.kind() == "token_tree")
        && name
            .next_sibling()
            .is_none_or(|next| !matches!(next.kind(), "token_tree" | "!"))
}

/// The text of a file and the way up its syntax tree.
struct Source<'tree> {
    bytes: &'tree [u8],
    root: tree_sitter::Node<'tree>,
    /// The way from the root down to the last node asked about.
    path: RefCell<Vec<tree_sitter::Node<'tree>>>,
}

impl<'tree> Source<'tree> {
    fn new(tree: &'tree tree_sitter::Tree, bytes: &'tree [u8]) -> Self {
        Self {
            bytes,
            root: tree.root_node(),
            path: RefCell::default(),
        }
    }

    fn text(&self, node: tree_sitter::Node<'tree>) -> String {
        String::from_utf8_lossy(&self.bytes[node.byte_range()]).into_owned()
    }

    /// What [`tree_sitter::Node::parent`] returns. That searches down from
    /// the root on every call, past all the items before `node`; this
    /// continues from the last node asked about, which is usually near.
    fn parent(&self, node: tree_sitter::Node<'tree>) -> Option<tree_sitter::Node<'tree>> {
        let mut path = self.path.borrow_mut();
        if let Some(index) = path.iter().position(|known| *known == node) {
            return index.checked_sub(1).map(|parent| path[parent]);
        }
        let range = node.byte_range();
        while path
            .last()
            .is_some_and(|n| n.start_byte() > range.start || n.end_byte() < range.end)
        {
            path.pop();
        }
        if path.is_empty() {
            path.push(self.root);
        }
        loop {
            let last = *path.last()?;
            match last.child_with_descendant(node) {
                Some(child) if child == node => return Some(last),
                Some(child) if child != last => path.push(child),
                _ => {
                    path.clear();
                    return node.parent();
                }
            }
        }
    }
}

/// An item that can enclose others while names are worked out.
#[derive(Debug, Clone, Copy)]
enum Container {
    Definition(usize),
    Scope(usize),
}

/// A call whose callee no name tells (`@dynamic.<form>`).
fn read_dynamic_call<'tree>(
    found: &QueryMatch<'_, 'tree>,
    names: &[&str],
    source: &Source<'tree>,
) -> Option<RefCapture> {
    let (form, call) = found.captures().iter().find_map(|capture| {
        let name = names[capture.index as usize];
        let form = name.strip_prefix(DYNAMIC).filter(|_| name != DYNAMIC_KEY)?;
        Some((DynamicForm::from_name(form)?, capture.node))
    })?;
    let object = captured_node(found, names, "name")?;
    let written: String = source
        .text(object)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let name: String = written.chars().take(MAX_DYNAMIC_NAME).collect();
    let key = captured_node(found, names, DYNAMIC_KEY).and_then(|key| string_literal(key, source));
    Some(RefCapture {
        kind: EdgeKind::Calls,
        name,
        receiver: Receiver::None,
        qualifier: None,
        name_range: (object.start_byte(), object.end_byte()),
        range: (call.start_byte(), call.end_byte()),
        line: call.start_position().row as u64 + 1,
        dynamic: Some((form, key)),
        misparsed: false,
        arguments: Vec::new(),
    })
}

fn has_error_child(node: tree_sitter::Node<'_>) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor).any(|child| child.is_error())
}

/// Whether a capture of `found` is named with `prefix`.
fn has_capture(found: &QueryMatch<'_, '_>, names: &[&str], prefix: &str) -> bool {
    found
        .captures()
        .iter()
        .any(|capture| names[capture.index as usize].starts_with(prefix))
}

/// The text of a string literal without its quotes; `None` for anything
/// else, an interpolated string included.
fn string_literal<'tree>(node: tree_sitter::Node<'tree>, source: &Source<'tree>) -> Option<String> {
    if !node.kind().contains("string") {
        return None;
    }
    let mut cursor = node.walk();
    let mut text = String::new();
    for part in node.named_children(&mut cursor) {
        match part.kind() {
            "string_content" | "string_fragment" | "escape_sequence" => {
                text.push_str(&source.text(part));
            }
            "string_start" | "string_end" => {}
            _ => return None,
        }
    }
    Some(text)
}

/// The node of the capture called `wanted` in `found`.
fn captured_node<'tree>(
    found: &QueryMatch<'_, 'tree>,
    names: &[&str],
    wanted: &str,
) -> Option<tree_sitter::Node<'tree>> {
    found
        .captures()
        .iter()
        .find(|capture| names[capture.index as usize] == wanted)
        .map(|capture| capture.node)
}

/// Marks the calls by a name alone that mean a variable declared before
/// them in an enclosing scope as calls of a variable, and drops such uses,
/// unless a definition of that name lies in the scope too.
fn drop_shadowed(
    references: &mut Vec<RefCapture>,
    shadows: &[Shadow],
    definitions: &BTreeMap<(usize, usize), Captured>,
) {
    if shadows.is_empty() {
        return;
    }
    let within =
        |outer: (usize, usize), inner: (usize, usize)| outer.0 <= inner.0 && inner.1 <= outer.1;
    let means_variable = |call: &RefCapture| {
        shadows.iter().any(|shadow| {
            shadow.name == call.name
                && shadow.at <= call.name_range.0
                && within(shadow.scope, call.name_range)
                && !definitions
                    .values()
                    .any(|d| d.name == call.name && within(shadow.scope, d.range))
        })
    };
    let by_variable = |call: &RefCapture| {
        matches!(call.receiver, Receiver::Name | Receiver::NameOrMember)
            && call.qualifier.is_none()
            && call.dynamic.is_none()
            && means_variable(call)
    };
    references.retain(|r| !((r.kind == EdgeKind::Uses || r.misparsed) && by_variable(r)));
    for call in references.iter_mut() {
        if call.kind == EdgeKind::Calls && by_variable(call) {
            call.dynamic = Some((DynamicForm::Variable, None));
        }
    }
}

/// Whether a captured function or method has no body: a C or C++
/// declarator in a declaration rather than a definition, or a TypeScript
/// signature.
fn is_declaration<'tree>(node: tree_sitter::Node<'tree>, source: &Source<'tree>) -> bool {
    match node.kind() {
        "function_signature" | "method_signature" | "abstract_method_signature" => true,
        "function_declarator" => {
            let mut current = node;
            while let Some(parent) = source.parent(current) {
                match parent.kind() {
                    "pointer_declarator" | "reference_declarator" | "parenthesized_declarator" => {
                        current = parent;
                    }
                    kind => return matches!(kind, "declaration" | "field_declaration"),
                }
            }
            false
        }
        _ => false,
    }
}

/// The definitions lying in one of `ranges`.
fn definitions_within(nodes: &[Node], ranges: &[(usize, usize)]) -> Vec<NodeId> {
    nodes
        .iter()
        .filter(|node| node.kind != NodeKind::File)
        .filter(|node| {
            ranges
                .iter()
                .any(|&(start, end)| start <= node.span.start_byte && node.span.end_byte <= end)
        })
        .map(|node| node.id.clone())
        .collect()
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

    fn finish(
        self,
        source_len: usize,
        lines: u64,
        references: Vec<RefCapture>,
        bindings: Vec<BindingCapture>,
        type_of: Vec<TypeOfCapture>,
    ) -> FileGraph {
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
        let mut seen_dynamic = HashSet::new();
        graph.bindings = self.bindings(bindings);
        let declared_again = declared_more_than_once(&graph.bindings);
        for (reference, innermost) in references.into_iter().zip(innermost) {
            let Some(from) = self.owner_of(&reference, innermost) else {
                continue;
            };
            if let Some((form, key)) = reference.dynamic {
                let call = DynamicCall {
                    from,
                    form,
                    name: reference.name,
                    key,
                    line: reference.line,
                };
                if seen_dynamic.insert(call.clone()) {
                    graph.dynamic_calls.push(call);
                }
                continue;
            }
            // The object of a call on a value may be another variable of
            // the same name further down.
            let object = reference
                .qualifier
                .as_deref()
                .and_then(|object| object.split('.').next());
            let scope = innermost.map_or("", |i| self.qualified[i].as_str());
            for (index, value) in reference.arguments.iter().cloned() {
                graph.call_arguments.push(CallArgument {
                    call: Reference {
                        from: from.clone(),
                        name: reference.name.clone(),
                        kind: reference.kind.clone(),
                        receiver: reference.receiver,
                        qualifier: reference.qualifier.clone(),
                        line: reference.line,
                    },
                    index,
                    value,
                });
            }
            let per_line = matches!(
                reference.receiver,
                Receiver::Value | Receiver::ValueOrModule
            ) && object
                .is_some_and(|object| declared_again.contains(&(scope, object)));
            if seen.insert((
                from.clone(),
                reference.name.clone(),
                reference.kind.to_string(),
                reference.receiver,
                reference.qualifier.clone(),
                per_line.then_some(reference.line),
            )) {
                graph.references.push(Reference {
                    from,
                    name: reference.name,
                    kind: reference.kind,
                    receiver: reference.receiver,
                    qualifier: reference.qualifier,
                    line: reference.line,
                });
            }
        }
        graph.type_of = self.type_of(type_of);
        graph
    }

    /// Names each alias and function by its definition's qualified name.
    fn type_of(&self, captured: Vec<TypeOfCapture>) -> Vec<TypeOf> {
        let by_name: HashMap<usize, usize> = self
            .definitions
            .iter()
            .enumerate()
            .map(|(index, definition)| (definition.name_range.0, index))
            .collect();
        let mut rows = Vec::new();
        for row in captured {
            let qualified_name = by_name
                .get(&row.at)
                .map_or_else(|| row.name.clone(), |&index| self.qualified[index].clone());
            let row = TypeOf {
                kind: row.kind,
                qualified_name,
                name: row.name,
                types: row.types,
            };
            if !rows.contains(&row) {
                rows.push(row);
            }
        }
        rows
    }

    /// Places each binding: a local of the innermost function around it, a
    /// field of the innermost type, or a name at the top level of the file.
    fn bindings(&self, captured: Vec<BindingCapture>) -> Vec<Binding> {
        let positions: Vec<usize> = captured.iter().map(|b| b.at).collect();
        let innermost = self.innermost_at(&positions);
        let mut bindings = Vec::new();
        for (binding, innermost) in captured.into_iter().zip(innermost) {
            let around = innermost.map(|i| (&self.definitions[i], self.qualified[i].as_str()));
            let is_type = |kind: &NodeKind| matches!(kind, NodeKind::Type | NodeKind::Module);
            let (scope, is_field) = match around {
                // A parameter of what is no definition (a JavaScript
                // constructor) is none of the type's fields.
                Some((definition, _))
                    if is_type(&definition.kind)
                        && binding.parameter
                        && !binding.through_enclosing =>
                {
                    continue;
                }
                Some((definition, qualified)) if is_type(&definition.kind) => {
                    (qualified.to_owned(), true)
                }
                // A field set in a method belongs to the method's type.
                Some((definition, qualified)) if binding.through_enclosing => {
                    let owner = qualified
                        .strip_suffix(definition.name.as_str())
                        .and_then(|outer| outer.strip_suffix(self.separator))
                        .unwrap_or_default();
                    if owner.is_empty() {
                        continue;
                    }
                    (owner.to_owned(), true)
                }
                Some((_, qualified)) => (qualified.to_owned(), false),
                None if binding.through_enclosing => continue,
                None => (String::new(), false),
            };
            let binding = Binding {
                scope,
                is_field,
                name: binding.name,
                types: binding.types,
                inferred: binding.inferred,
                line: binding.line,
            };
            if !bindings.contains(&binding) {
                bindings.push(binding);
            }
        }
        bindings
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
        "uses" => EdgeKind::Uses,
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

    #[cfg(feature = "lang-rust")]
    #[test]
    fn the_remembered_path_gives_the_same_parents_as_the_tree() {
        let bytes = include_bytes!("extract.rs");
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(bytes, None).unwrap();
        let mut nodes = vec![tree.root_node()];
        let mut next = 0;
        while let Some(node) = nodes.get(next).copied() {
            nodes.extend((0..node.child_count()).filter_map(|i| node.child(i)));
            next += 1;
        }
        let source = Source::new(&tree, bytes);
        // Level by level, then far apart.
        let apart = (0..nodes.len()).map(|i| i * 7919 % nodes.len());
        for index in (0..nodes.len()).chain(apart).step_by(3) {
            let node = nodes[index];
            assert_eq!(source.parent(node), node.parent(), "{node:?}");
        }
    }
}
