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
    /// A function or method named without being called: passed, assigned
    /// or written in an initializer, as a callback is registered.
    Uses,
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
            (Self::Uses, kind) => matches!(
                kind,
                NodeKind::Function | NodeKind::Method | NodeKind::Custom(_)
            ),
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
            "uses" => Self::Uses,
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
            Self::Uses => "uses",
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
    pub bindings: Vec<Binding>,
    pub type_of: Vec<TypeOf>,
    /// Definitions visible only in this file and the files including it
    /// (C and C++ internal linkage).
    pub file_local: Vec<NodeId>,
    /// Functions and methods declared without a body: a C or C++
    /// prototype, a TypeScript signature.
    pub declarations: Vec<NodeId>,
    /// Calls whose callee no name tells.
    pub dynamic_calls: Vec<DynamicCall>,
    /// The fields of C and C++ struct and class bodies, in order.
    pub field_slots: Vec<FieldSlot>,
    /// Functions and fields stored in fields (C and C++ function pointers).
    pub registrations: Vec<Registration>,
    /// Arguments of calls that may name functions (C and C++).
    pub call_arguments: Vec<CallArgument>,
}

/// A field of a struct or class body, by its place among the fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldSlot {
    /// The struct's name, or the typedef naming an anonymous struct.
    pub owner: String,
    /// From 0; each declarator counts (`int a, b;` is two fields).
    pub index: u32,
    pub name: String,
    /// Written as a function pointer (`int (*run)(int)`).
    pub function_pointer: bool,
}

/// Something stored in a field: a function, or what another field holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    /// The definition it is written in, or the file.
    pub from: NodeId,
    pub target: RegisteredIn,
    pub value: RegisteredValue,
    pub line: u64,
}

/// The field a [`Registration`] stores into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisteredIn {
    /// An initializer of a value or array of the struct type written
    /// (`struct cmd cmds[] = { { cmd_add } }`, `.run = f`).
    Initializer { struct_type: String, slot: Slot },
    /// An assignment to a field of an object path (`x->run = f`), whose
    /// type is found when it is resolved.
    Assignment { object: String, field: String },
}

/// A field named, or taken by its place in a positional initializer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slot {
    Named(String),
    Index(u32),
}

/// What a [`Registration`] stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisteredValue {
    /// A function named so, qualified or not (`&View::worker`).
    Function {
        name: String,
        qualifier: Option<String>,
    },
    /// What a field of another object path holds (`a->f = b->g`).
    Field { object: String, field: String },
    /// A parameter of the function it is written in, by position: what its
    /// callers pass there (`timer->timer_cb = timer_xcb`).
    Parameter { index: u32 },
}

/// A value passed to a call that may name a function: a name, `&name` or a
/// qualified name. Kept for C and C++, whose callbacks reach fields through
/// parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallArgument {
    /// The call, as its reference was written at this place.
    pub call: Reference,
    /// Position among the call's arguments, from 0.
    pub index: u32,
    /// A function by name, or a parameter of the calling function.
    pub value: RegisteredValue,
}

/// A call whose callee no name tells: of a variable, of a computed member
/// or through Python's `getattr`. Never resolved; reported where the graph
/// stops knowing.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DynamicCall {
    pub from: NodeId,
    pub form: DynamicForm,
    /// The variable called, or the object the member is taken from, as
    /// written.
    pub name: String,
    /// The member's key when it is a string literal.
    pub key: Option<String>,
    pub line: u64,
}

/// How a [`DynamicCall`] names what it calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DynamicForm {
    /// A variable or parameter: `cb(x)`, `(*fp)(x)`.
    Variable,
    /// A computed member: `handlers[key]()`.
    Member,
    /// Python's `getattr(obj, name)`.
    Getattr,
}

impl DynamicForm {
    /// The name stored and captured (`@dynamic.member`).
    pub fn name(self) -> &'static str {
        match self {
            DynamicForm::Variable => "variable",
            DynamicForm::Member => "member",
            DynamicForm::Getattr => "getattr",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "variable" => Some(DynamicForm::Variable),
            "member" => Some(DynamicForm::Member),
            "getattr" => Some(DynamicForm::Getattr),
            _ => None,
        }
    }
}

/// What a type alias stands for, or what a function returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeOf {
    pub kind: TypeOfKind,
    /// Of the alias or function.
    pub qualified_name: String,
    pub name: String,
    /// Type names as written, as in [`Binding::types`].
    pub types: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeOfKind {
    Alias,
    Returns,
}

impl TypeOfKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Alias => "alias",
            Self::Returns => "returns",
        }
    }

    /// The inverse of [`TypeOfKind::name`]; unknown names mean `Alias`.
    pub fn from_name(name: &str) -> Self {
        if name == "returns" {
            Self::Returns
        } else {
            Self::Alias
        }
    }
}

/// How many aliases of aliases are followed.
const MAX_ALIAS_DEPTH: usize = 4;

/// The types a value has, given the types it was declared with: aliases
/// are replaced by what they stand for, and an inferred name that is a
/// function by what the function returns, which makes the types declared.
/// `type_of` gives the stored aliases and return types of a name.
pub fn expand_types(
    written: &[String],
    inferred: bool,
    type_of: &mut dyn FnMut(&str) -> Vec<TypeOf>,
) -> (Vec<String>, bool) {
    let mut out = Vec::new();
    let mut returned = false;
    for name in written {
        let returns: Vec<String> = if inferred {
            matching(type_of, name, TypeOfKind::Returns)
        } else {
            Vec::new()
        };
        if returns.is_empty() {
            expand_alias(name, type_of, 0, &mut out);
        } else {
            returned = true;
            for name in &returns {
                expand_alias(name, type_of, 0, &mut out);
            }
        }
    }
    (out, inferred && !returned)
}

fn expand_alias(
    name: &str,
    type_of: &mut dyn FnMut(&str) -> Vec<TypeOf>,
    depth: usize,
    out: &mut Vec<String>,
) {
    let stands_for = if depth < MAX_ALIAS_DEPTH {
        matching(type_of, name, TypeOfKind::Alias)
    } else {
        Vec::new()
    };
    if stands_for.is_empty() {
        if !out.iter().any(|known| known == name) {
            out.push(name.to_owned());
        }
        return;
    }
    for target in stands_for {
        // `typedef struct Loop Loop;` names itself.
        let depth = if target == name {
            MAX_ALIAS_DEPTH
        } else {
            depth + 1
        };
        expand_alias(&target, type_of, depth, out);
    }
}

/// The types of `kind` stored for what `written` names, as far as its
/// qualifiers tell the definitions apart.
fn matching(
    type_of: &mut dyn FnMut(&str) -> Vec<TypeOf>,
    written: &str,
    kind: TypeOfKind,
) -> Vec<String> {
    let mut types = Vec::new();
    for row in type_of(last_part(written)) {
        if row.kind == kind && same_tail(&row.qualified_name, written) {
            for name in row.types {
                if !types.contains(&name) {
                    types.push(name);
                }
            }
        }
    }
    types
}

/// A variable, parameter or field and the types it was declared with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    /// Qualified name of the function it is local to, empty at the top
    /// level of the file; for a field, of the type it belongs to.
    pub scope: String,
    pub is_field: bool,
    pub name: String,
    /// Type names as written, possibly qualified (`index::Store`); a value
    /// of a union type has several.
    pub types: Vec<String>,
    /// Whether the types come from a constructor in the initializer, which
    /// looks the same as a function call.
    pub inferred: bool,
    /// Line of the declaration, from 1; 0 where unknown.
    pub line: u64,
}

/// Qualifier of a call on a field of the enclosing object
/// (`self.store.load()`): this prefix, then the field's name.
pub const ENCLOSING_FIELD: &str = "self.";

/// Ends a step of an object path that calls what it names, its arguments
/// left out: `repo.find()`.
pub const CALL_STEP: &str = "()";

/// A step of an object path that takes an element of the collection before
/// it (`items.[]`), and the prefix of a type that a collection holds
/// (`[]Item` for `Vec<Item>`).
pub const ELEMENT_STEP: &str = "[]";
/// The same for the keys of a map (`Map<Key, Value>` holds `[k]Key`).
pub const KEY_STEP: &str = "[k]";
/// The same for the values of a map (`[v]Value`).
pub const VALUE_STEP: &str = "[v]";
/// Steps that take a part of what a collection holds.
pub const HELD_STEPS: &[&str] = &[ELEMENT_STEP, KEY_STEP, VALUE_STEP];

/// Whether a stored type is an object path, worked out step by step, rather
/// than a type's name.
pub fn is_object_path(written: &str) -> bool {
    written.contains(CALL_STEP) || written.split('.').any(|step| HELD_STEPS.contains(&step))
}

/// What a library method that iterates (`iter`, `keys`, `values`,
/// `enumerate` and the like) gives when called on collections of `types`,
/// as collections again: `values()` on a `Map<K, V>` holds `[]V`,
/// `enumerate()` on a `Vec<T>` holds pairs with the value `[v]T`. `None`
/// for any other method, or where `types` are no collections.
pub fn adapted_types(types: &[String], method: &str) -> Option<Vec<String>> {
    let (from, to) = match method {
        "iter" | "iter_mut" | "into_iter" | "items" | "entries" | "drain" => {
            return types
                .iter()
                .any(|name| HELD_STEPS.iter().any(|step| name.starts_with(step)))
                .then(|| types.to_vec());
        }
        "keys" => (KEY_STEP, ELEMENT_STEP),
        "values" | "values_mut" => (VALUE_STEP, ELEMENT_STEP),
        "enumerate" => (ELEMENT_STEP, VALUE_STEP),
        _ => return None,
    };
    let adapted: Vec<String> = held_types(types, from)
        .into_iter()
        .map(|name| format!("{to}{name}"))
        .collect();
    (!adapted.is_empty()).then_some(adapted)
}

/// What collections of `types` hold of the part `step` names.
pub fn held_types(types: &[String], step: &str) -> Vec<String> {
    types
        .iter()
        .filter_map(|name| name.strip_prefix(step))
        .map(str::to_owned)
        .collect()
}

/// One step of an object path such as `self.repo.find().items`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step<'a> {
    /// Possibly qualified for a call of a function (`app::make`).
    pub name: &'a str,
    pub call: bool,
}

/// The steps of an object path, in the order they are taken.
pub fn steps(path: &str) -> Vec<Step<'_>> {
    path.split('.')
        .filter(|step| !step.is_empty())
        .map(|step| match step.strip_suffix(CALL_STEP) {
            Some(name) => Step { name, call: true },
            None => Step {
                name: step,
                call: false,
            },
        })
        .collect()
}

/// The binding `object` means where `site` refers to it: a local of the
/// innermost enclosing function, else a field of an enclosing type or of a
/// type one inherits from, else a name at the top level of the file.
/// `object` starting with [`ENCLOSING_FIELD`] is looked up among fields
/// only.
pub fn binding_for<'b>(
    bindings: impl IntoIterator<Item = (&'b std::path::Path, &'b Binding)>,
    object: &str,
    site: &ReferenceSite<'_>,
) -> Option<(&'b std::path::Path, &'b Binding)> {
    let (fields_only, name) = match object.strip_prefix(ENCLOSING_FIELD) {
        Some(field) => (true, field),
        None => (false, object),
    };
    let parts: Vec<&str> = site
        .scope
        .split(['.', ':'])
        .filter(|p| !p.is_empty())
        .collect();
    // Of the locals of one function, the last declared before the site.
    let declared = |binding: &Binding| {
        let before = binding.line == 0 || site.line == 0 || binding.line <= site.line;
        if before { binding.line + 1 } else { 0 }
    };
    let rank = |path: &std::path::Path, binding: &Binding| -> Option<(u8, usize, u64)> {
        if binding.name != name {
            return None;
        }
        if binding.is_field {
            let owner = last_part(&binding.scope);
            if encloses(&binding.scope, site.scope) && !binding.scope.is_empty() {
                Some((4, binding.scope.len(), 0))
            } else if parts.contains(&owner) {
                Some((3, 0, 0))
            } else if site
                .enclosing
                .iter()
                .any(|q| q.bases.iter().any(|b| b == owner))
            {
                Some((2, 0, 0))
            } else {
                None
            }
        } else if fields_only || !encloses(&binding.scope, site.scope) {
            None
        } else if path != site.path {
            // A top-level name of a file the referring one imports.
            let imported = site.imported.is_some_and(|files| files.contains(path));
            (binding.scope.is_empty() && imported).then_some((0, 0, 0))
        } else if binding.scope.is_empty() {
            Some((1, 0, 0))
        } else {
            Some((5, binding.scope.len(), declared(binding)))
        }
    };
    bindings
        .into_iter()
        .filter_map(|(path, binding)| rank(path, binding).map(|rank| (rank, (path, binding))))
        // A written type over one inferred from the initializer.
        .max_by_key(|(rank, (_, binding))| (*rank, !binding.inferred))
        .map(|(_, found)| found)
}

/// A type a value was declared with, and what the project knows of it.
#[derive(Debug, Clone, Copy)]
pub struct ValueType<'a> {
    /// As written, possibly qualified (`index::Store`).
    pub written: &'a str,
    /// What the project knows of its last part.
    pub known: &'a Qualifier,
    pub inferred: bool,
}

impl ValueType<'_> {
    /// The project's definitions of the type, as far as the written
    /// qualifiers tell them apart.
    fn definitions(&self) -> impl Iterator<Item = &Node> {
        self.known
            .definitions
            .iter()
            .filter(|d| same_tail(&d.qualified_name, self.written))
    }

    fn has_own_member(&self, candidate: &Candidate) -> bool {
        let container = candidate.container();
        last_part(container) == self.known.name
            && same_tail(container, self.written)
            && self.definitions().next().is_some()
    }

    fn has_inherited_member(&self, candidate: &Candidate) -> bool {
        let container = candidate.container();
        self.known
            .bases
            .iter()
            .any(|base| last_part(container) == base)
    }
}

/// Whether one qualified name ends with the other, part by part.
pub fn same_tail(a: &str, b: &str) -> bool {
    let parts = |name| {
        let name: &str = name;
        name.split(['.', ':']).filter(|p| !p.is_empty()).rev()
    };
    parts(a).zip(parts(b)).all(|(a, b)| a == b)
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
    /// Written by a tool rather than by hand; its definitions are listed
    /// after hand-written ones of the same name.
    pub generated: bool,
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

/// Methods of the standard collections, strings, iterators, files and output
/// streams of the built-in languages, and of the DOM.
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
    "print",
    "println",
    "printf",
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

/// Most functions a call through a field may hold for a path search to
/// pass through it (design 5.16).
pub const DEFAULT_MAX_PATH_FANOUT: usize = 50;
/// The name of a JavaScript or TypeScript constructor's method node.
const JS_CONSTRUCTOR: &str = "constructor";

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
    /// Called through a field more functions are stored in than a
    /// reference may link to.
    TooManyStored,
}

/// A reference that has definitions to link but no way to choose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmbiguousReference {
    pub name: String,
    pub kind: EdgeKind,
    pub candidates: usize,
    pub reason: Ambiguity,
}

/// A reference made by a definition that links to nothing, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnlinkedReference {
    pub name: String,
    pub kind: EdgeKind,
    pub line: u64,
    pub why: Unlinked,
}

/// Why a reference links to nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unlinked {
    /// Made through a field of the project type `owner`, which holds what
    /// is called: a function pointer or a stored callback.
    ThroughField { owner: String },
    /// Made on a value of the project type named, which has no member of
    /// that name the graph knows.
    NoMember(String),
    /// Definitions of the name exist, but nothing shows which one is meant.
    Ambiguous {
        candidates: usize,
        reason: Ambiguity,
    },
    /// Definitions of the name exist, none of them one the reference can
    /// mean: of another kind, out of its sight or outside its qualifier.
    OutOfReach,
    /// Made on a value of the type named, which the project does not define.
    LibraryType(String),
    /// Qualified with the name given (a namespace, module or type) that no
    /// definition of the name lies in: as a rule a library's.
    OutsideQualifier(String),
    /// Nothing in the project has the name: a library's or a macro's.
    NoDefinition,
    /// No name tells what is called (a [`DynamicCall`]); the key, when
    /// written as a string literal.
    Dynamic {
        form: DynamicForm,
        key: Option<String>,
    },
}

/// A set of files one file imports, directly or not.
pub trait ImportedFiles: std::fmt::Debug {
    /// Whether the file at the stored `path` is in the set.
    fn contains(&self, path: &std::path::Path) -> bool;
}

/// Where a reference stands and how it is written.
#[derive(Debug, Clone, Copy)]
pub struct ReferenceSite<'a> {
    /// The referring file, project-relative with `/` separators, as stored.
    pub path: &'a std::path::Path,
    /// Line of the reference, from 1; 0 for a lookup on behalf of no line.
    pub line: u64,
    /// Qualified name of the definition making the reference; empty at the
    /// top level of the file.
    pub scope: &'a str,
    pub kind: &'a EdgeKind,
    pub receiver: Receiver,
    /// For a call on a value or module, the name of what it is made on.
    pub qualifier: Option<&'a Qualifier>,
    /// What is known of each part of `scope`.
    pub enclosing: &'a [&'a Qualifier],
    /// For a call on a value, the types it was declared with.
    pub types: &'a [ValueType<'a>],
    /// The files the referring file imports, directly or through the files
    /// those import; `None` where they are not known, which hides the
    /// definitions local to other files.
    pub imported: Option<&'a dyn ImportedFiles>,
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
    /// Visible only in its own file and the files including it.
    pub file_local: bool,
    /// Declared without a body; its definitions stand for it.
    pub declaration: bool,
}

impl Candidate {
    /// A local function can be handed out, so only a reference that is known
    /// not to be made on a value rules it out.
    fn is_visible_from(&self, site: &ReferenceSite<'_>) -> bool {
        if self.file_local
            && self.node.path != site.path
            && !site
                .imported
                .is_some_and(|files| files.contains(&self.node.path))
        {
            return false;
        }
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
        let path = &self.node.path;
        let directories = path.parent().into_iter().flat_map(std::path::Path::iter);
        let spells = |part: &std::ffi::OsStr| {
            part.to_str().is_some_and(|part| {
                part.len() == qualifier.len()
                    && part
                        .bytes()
                        .zip(qualifier.bytes())
                        .all(|(a, b)| if a == b'-' { b == b'_' } else { a == b })
            })
        };
        directories.chain(path.file_stem()).any(spells)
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
pub fn last_part(qualified: &str) -> &str {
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
    if on_value && !site.types.is_empty() {
        // An override over what it overrides.
        let own = |c: &Candidate| site.types.iter().any(|t| t.has_own_member(c));
        let inherited = |c: &Candidate| site.types.iter().any(|t| t.has_inherited_member(c));
        if possible.iter().any(|c| own(c)) {
            possible.retain(|c| own(c));
            is_known_member = true;
        } else if possible.iter().any(|c| inherited(c)) {
            possible.retain(|c| inherited(c));
            is_known_member = true;
        } else if site
            .types
            .iter()
            .all(|t| !t.inferred && t.definitions().next().is_none())
        {
            // A library type's member.
            return Resolution::Unresolved;
        }
    }
    if let Some(qualifier) = site.qualifier.filter(|_| !is_known_member) {
        match site.receiver {
            Receiver::File => narrow_to_imported(&mut possible, &qualifier.name, site.path),
            _ if on_value => is_known_member = qualifier.narrow_members(&mut possible),
            _ => qualifier.narrow(&mut possible),
        }
    }
    let by_name = matches!(
        site.receiver,
        Receiver::Name | Receiver::NameOrMember | Receiver::None
    );
    if let Some(imported) = site.imported.filter(|_| by_name) {
        narrow_to_imported_files(&mut possible, site.path, imported);
    }
    if *site.kind == EdgeKind::Uses {
        narrow_uses(&mut possible, site, by_name);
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

    let file = site.path.as_os_str();
    let directory = directory_of(site.path);
    for scope in &rules.scopes {
        let mut in_scope: Vec<&Candidate> = possible
            .iter()
            .copied()
            .filter(|c| match scope {
                ReferenceScope::File => c.node.path.as_os_str() == file,
                ReferenceScope::Directory => directory_of(&c.node.path) == directory,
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
        let in_scope = definitions_for_declarations(in_scope, &possible, rules.max_candidates);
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

/// Keeps the definitions in the referring file and the files it imports,
/// where some lie there and some do not. A definition elsewhere stays if it
/// has the qualified name of one kept, and either shares its file stem or
/// no other file of its own stem declares it: `impl.cpp` defining what the
/// included `api.h` declares stays, `two.cpp` beside its own `two.h` does
/// not.
/// Narrows the candidates of a `uses` reference (a function named as a
/// value).
fn narrow_uses(possible: &mut Vec<&Candidate>, site: &ReferenceSite<'_>, by_name: bool) {
    // A type named as a value (an exception type given to a test macro) is
    // not its constructor, which cannot be named so.
    possible.retain(|c| !c.is_constructor() && c.node.name != JS_CONSTRUCTOR);
    if by_name && site.qualifier.is_none() {
        // Most names passed or assigned are variables and constants, so a
        // function named alone needs more than a call does: it must lie in
        // the file or in a file it imports, or be declared there (a C
        // prototype in an included header, defined in another source).
        let seen = |c: &Candidate| {
            c.node.path.as_os_str() == site.path.as_os_str()
                || site
                    .imported
                    .is_some_and(|imported| imported.contains(&c.node.path))
        };
        let declared: Vec<(String, NodeKind)> = possible
            .iter()
            .filter(|c| c.declaration && seen(c))
            .map(|c| (c.node.qualified_name.clone(), c.node.kind.clone()))
            .collect();
        possible.retain(|c| {
            seen(c)
                || declared
                    .iter()
                    .any(|(name, kind)| *name == c.node.qualified_name && *kind == c.node.kind)
        });
    }
}

fn narrow_to_imported_files(
    candidates: &mut Vec<&Candidate>,
    from: &std::path::Path,
    imported: &dyn ImportedFiles,
) {
    let seen: Vec<bool> = candidates
        .iter()
        .map(|c| c.node.path.as_os_str() == from.as_os_str() || imported.contains(&c.node.path))
        .collect();
    let mut inside: Vec<&Candidate> = Vec::new();
    let mut outside: Vec<&Candidate> = Vec::new();
    for (&candidate, &seen) in candidates.iter().zip(&seen) {
        if seen {
            inside.push(candidate);
        } else {
            outside.push(candidate);
        }
    }
    if inside.is_empty() || outside.is_empty() {
        return;
    }
    let same_stem =
        |a: &Candidate, b: &Candidate| a.node.path.file_stem() == b.node.path.file_stem();
    let defines_kept = |c: &Candidate| {
        let kept = |k: &&Candidate| k.node.qualified_name == c.node.qualified_name;
        let declared_apart = outside.iter().any(|o| {
            o.node.qualified_name == c.node.qualified_name
                && o.node.path != c.node.path
                && same_stem(o, c)
        });
        inside.iter().any(|k| kept(k) && same_stem(k, c))
            || (inside.iter().any(kept) && !declared_apart)
    };
    let mut seen = seen.into_iter();
    candidates.retain(|c| seen.next().unwrap_or(false) || defines_kept(c));
}

/// The directory of a stored path, which is project-relative with `/`
/// separators: compared as bytes, as `Path::parent` would compare them
/// part by part.
fn directory_of(path: &std::path::Path) -> &[u8] {
    let bytes = path.as_os_str().as_encoded_bytes();
    let end = bytes.iter().rposition(|&b| b == b'/').unwrap_or(0);
    &bytes[..end]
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
/// Each declaration replaced by the definitions of its qualified name and
/// kind among `reachable` (narrowed as the declaration was, so to the files
/// that implement what the referring file includes): a call means the body,
/// not the prototype in a header. A declaration stays where it has none, or
/// more than `max_candidates` (a hook such as `setUp` that every test file
/// defines), since linking those would guess.
fn definitions_for_declarations<'a>(
    found: Vec<&'a Candidate>,
    reachable: &[&'a Candidate],
    max_candidates: usize,
) -> Vec<&'a Candidate> {
    if !found.iter().any(|c| c.declaration) {
        return found;
    }
    let mut kept: Vec<&Candidate> = Vec::with_capacity(found.len());
    for &candidate in &found {
        if !candidate.declaration {
            kept.push(candidate);
            continue;
        }
        let definitions: Vec<&Candidate> = reachable
            .iter()
            .copied()
            .filter(|c| {
                !c.declaration
                    && c.node.kind == candidate.node.kind
                    && c.node.qualified_name == candidate.node.qualified_name
            })
            .collect();
        if definitions.is_empty() || meanings(&definitions) > max_candidates {
            kept.push(candidate);
            continue;
        }
        for definition in definitions {
            let listed = |c: &&Candidate| c.node.id == definition.node.id;
            if !found.iter().any(listed) && !kept.iter().any(listed) {
                kept.push(definition);
            }
        }
    }
    kept
}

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
            line: 0,
            scope: "",
            kind,
            receiver,
            qualifier: None,
            enclosing: &[],
            types: &[],
            imported: None,
        };
        resolve_reference(&site, candidates.leak(), rules)
    }

    fn visible(node: Node) -> Candidate {
        Candidate {
            node,
            local_to: None,
            in_module: None,
            file_local: false,
            declaration: false,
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
            line: 0,
            scope,
            kind: if receiver == Receiver::File {
                &EdgeKind::Imports
            } else {
                &EdgeKind::Calls
            },
            receiver,
            qualifier,
            enclosing: &enclosing.iter().collect::<Vec<_>>(),
            types: &[],
            imported: None,
        };
        match resolve_reference(&site, candidates, &ReferenceRules::default()) {
            Resolution::Unresolved => Vec::new(),
            found => ids(&found),
        }
    }

    /// The ids a call on a value of `types` (written name, project type
    /// or not, inferred) links to, `None` without any.
    fn called_on_typed(
        receiver: Receiver,
        types: &[(&str, bool, bool)],
        candidates: &[Candidate],
    ) -> Option<Vec<String>> {
        let known: Vec<Qualifier> = types
            .iter()
            .map(|&(written, is_projects, _)| {
                let name = last_part(written);
                Qualifier {
                    name: name.to_owned(),
                    definitions: if is_projects {
                        let qualified = format!("app::index::{name}");
                        vec![item("src/t.h", NodeKind::Type, &qualified).node]
                    } else {
                        Vec::new()
                    },
                    bases: if name == "Store" {
                        vec!["Base".to_owned()]
                    } else {
                        Vec::new()
                    },
                }
            })
            .collect();
        let types: Vec<ValueType<'_>> = types
            .iter()
            .zip(&known)
            .map(|(&(written, _, inferred), known)| ValueType {
                written,
                known,
                inferred,
            })
            .collect();
        let site = ReferenceSite {
            path: std::path::Path::new("src/a.cpp"),
            line: 0,
            scope: "app::run",
            kind: &EdgeKind::Calls,
            receiver,
            qualifier: None,
            enclosing: &[],
            types: &types,
            imported: None,
        };
        match resolve_reference(&site, candidates, &ReferenceRules::default()) {
            Resolution::Unresolved => None,
            Resolution::Ambiguous { .. } => Some(Vec::new()),
            found @ Resolution::Targets(_) => Some(ids(&found)),
        }
    }

    #[test]
    fn a_call_on_a_typed_value_links_to_a_member_of_its_type() {
        use NodeKind::Method;
        let candidates = [
            item("src/a/store.cpp", Method, "app::index::Store::record"),
            item("src/a/log.cpp", Method, "app::Log::record"),
        ];
        let sizes = [
            item("src/b/base.h", Method, "app::Base::size"),
            item("src/b/other.h", Method, "app::Other::size"),
        ];
        let overridden = [
            item("src/a/store.h", Method, "app::index::Store::record"),
            item("src/b/base.h", Method, "app::Base::record"),
        ];
        assert_eq!(
            called_on_typed(Receiver::Value, &[("Store", true, false)], &overridden).unwrap(),
            ["src/a/store.h#app::index::Store::record"]
        );
        let call =
            |types: &[(&str, bool, bool)]| called_on_typed(Receiver::Value, types, &candidates);
        let store = ("index::Store", true, false);
        assert_eq!(
            call(&[store]).unwrap(),
            ["src/a/store.cpp#app::index::Store::record"]
        );
        // Inherited: `size` is a library method's name, but a known member.
        let size = |types: &[(&str, bool, bool)]| called_on_typed(Receiver::Value, types, &sizes);
        assert_eq!(size(&[store]).unwrap(), ["src/b/base.h#app::Base::size"]);
        // The outer type is a library's, the inner one has the member.
        assert_eq!(
            call(&[("std::unique_ptr", false, false), store]).unwrap(),
            ["src/a/store.cpp#app::index::Store::record"]
        );
        // Written in a namespace the project's type is not in.
        assert_eq!(call(&[("other::Store", true, false)]), None);
        // A library type's member makes no edge.
        assert_eq!(call(&[("std::string", false, false)]), None);
        // An inferred type may have been a function: the rules for a value
        // decide.
        assert_eq!(call(&[("makeStore", false, true)]).unwrap().len(), 2);
        // The project's type lacks the member: the rules for a value decide.
        assert_eq!(
            called_on_typed(Receiver::Value, &[("Log", true, false)], &sizes).unwrap(),
            [""; 0]
        );
    }

    #[test]
    fn object_paths_split_into_names_fields_and_calls() {
        let step = |name, call| Step { name, call };
        assert_eq!(
            steps("self.repo.find().items"),
            [
                step("self", false),
                step("repo", false),
                step("find", true),
                step("items", false)
            ]
        );
        assert_eq!(
            steps("app::make().run()"),
            [step("app::make", true), step("run", true)]
        );
    }

    #[test]
    fn aliases_and_factories_are_replaced_by_the_types_they_name() {
        let row = |kind, qualified: &str, types: &[&str]| TypeOf {
            kind,
            qualified_name: qualified.to_owned(),
            name: last_part(qualified).to_owned(),
            types: types.iter().map(|t| (*t).to_owned()).collect(),
        };
        let rows = [
            row(TypeOfKind::Alias, "app::Ptr", &["Store"]),
            row(TypeOfKind::Alias, "app::Handle", &["app::Ptr"]),
            row(TypeOfKind::Alias, "Loop", &["Loop"]),
            row(TypeOfKind::Returns, "app::makeStore", &["Handle"]),
            row(TypeOfKind::Returns, "other::makeLog", &["Log"]),
        ];
        let expand = |written: &[&str], inferred| {
            let written: Vec<String> = written.iter().map(|w| (*w).to_owned()).collect();
            let mut type_of = |name: &str| -> Vec<TypeOf> {
                rows.iter().filter(|r| r.name == name).cloned().collect()
            };
            expand_types(&written, inferred, &mut type_of)
        };
        let types = |list: &[&str]| list.iter().map(|t| (*t).to_owned()).collect::<Vec<_>>();
        assert_eq!(expand(&["Handle"], false), (types(&["Store"]), false));
        assert_eq!(expand(&["Loop"], false), (types(&["Loop"]), false));
        // A factory's return type is declared.
        assert_eq!(expand(&["makeStore"], true), (types(&["Store"]), false));
        // Written in a namespace the function is not in.
        assert_eq!(
            expand(&["app::makeLog"], true),
            (types(&["app::makeLog"]), true)
        );
        // Only an initializer calls a function.
        assert_eq!(
            expand(&["makeStore"], false),
            (types(&["makeStore"]), false)
        );
    }

    #[test]
    fn the_binding_of_an_object_is_the_innermost_one_that_encloses_the_call() {
        let binding = |scope: &str, is_field: bool, name: &str, ty: &str| Binding {
            scope: scope.to_owned(),
            is_field,
            name: name.to_owned(),
            types: vec![ty.to_owned()],
            inferred: false,
            line: 0,
        };
        let here = std::path::Path::new("src/a.cpp");
        let there = std::path::Path::new("src/a.h");
        let bindings = [
            (here, binding("", false, "db", "Global")),
            (there, binding("app::Store", true, "db", "Field")),
            (there, binding("app::Base", true, "log", "BaseField")),
            (here, binding("app::Store::open", false, "db", "Local")),
            (
                here,
                binding("app::Store::other", false, "log", "Elsewhere"),
            ),
            (there, binding("", false, "log", "OtherFile")),
        ];
        let enclosing = [Qualifier {
            name: "Store".to_owned(),
            bases: vec!["Base".to_owned()],
            ..Qualifier::default()
        }];
        let found = |scope: &str, object: &str| {
            let enclosing: Vec<&Qualifier> = enclosing
                .iter()
                .filter(|q| scope.contains(&q.name))
                .collect();
            let site = ReferenceSite {
                path: here,
                line: 0,
                scope,
                kind: &EdgeKind::Calls,
                receiver: Receiver::Value,
                qualifier: None,
                enclosing: &enclosing,
                types: &[],
                imported: None,
            };
            let found = binding_for(bindings.iter().map(|(p, b)| (*p, b)), object, &site);
            found.map(|(_, b)| b.types[0].clone())
        };
        assert_eq!(found("app::Store::open", "db").unwrap(), "Local");
        assert_eq!(found("app::Store::close", "db").unwrap(), "Field");
        assert_eq!(found("app::Store::open", "self.db").unwrap(), "Field");
        assert_eq!(found("main", "db").unwrap(), "Global");
        assert_eq!(found("app::Store::close", "log").unwrap(), "BaseField");
        assert_eq!(found("main", "log"), None);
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
    fn a_definition_local_to_its_file_is_hidden_where_imports_are_unknown() {
        let candidates = [Candidate {
            file_local: true,
            ..item("a.cpp", NodeKind::Function, "run")
        }];
        let call = |path| called(path, "load", Receiver::NameOrMember, None, &candidates);
        assert_eq!(call("a.cpp"), ["a.cpp#run"]);
        assert_eq!(call("b.cpp"), Vec::<String>::new());
    }

    #[test]
    fn a_declaration_stands_for_the_definitions_of_its_name() {
        let declared = |path, kind, qualified| Candidate {
            declaration: true,
            ..item(path, kind, qualified)
        };
        let candidates = [
            declared("api/codec.h", NodeKind::Function, "util::encode"),
            item("impl/codec.cpp", NodeKind::Function, "util::encode"),
            declared("api/codec.h", NodeKind::Function, "util::flush"),
        ];
        let call = |name| {
            let named: Vec<Candidate> = candidates
                .iter()
                .filter(|c| c.node.name == name)
                .cloned()
                .collect();
            called("api/use.cpp", "run", Receiver::Name, None, &named)
        };
        // The header lies nearer, in the referring file's directory.
        assert_eq!(call("encode"), ["impl/codec.cpp#util::encode"]);
        let hooks = [
            declared("api/unity.h", NodeKind::Function, "setUp"),
            item("t/a.c", NodeKind::Function, "setUp"),
            item("t/b.c", NodeKind::Function, "setUp"),
            item("t/c.c", NodeKind::Function, "setUp"),
            item("t/d.c", NodeKind::Function, "setUp"),
        ];
        assert_eq!(
            called("api/run.c", "run", Receiver::Name, None, &hooks),
            ["api/unity.h#setUp"]
        );
        assert_eq!(call("flush"), ["api/codec.h#util::flush"]);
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
