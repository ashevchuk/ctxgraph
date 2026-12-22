//! C and C++ fields that hold functions: the fields of each struct body in
//! order (`@slots`) and what is stored in them (`@register.*`).

use ctxgraph_core::graph::{
    FieldSlot, Node, NodeId, NodeKind, RegisteredIn, RegisteredValue, Slot,
};
use tree_sitter::QueryMatch;

use super::{QueryExtractor, Source, captured_node, unqualified};

/// A struct or class body, with `@slots.owner` naming the struct.
pub(super) const SLOTS: &str = "slots";
const SLOTS_OWNER: &str = "slots.owner";
/// Prefix of the captures of a registration.
pub(super) const REGISTER: &str = "register.";
/// The initializer of one value of `@register.type`.
const REGISTER_LIST: &str = "register.list";
/// The initializer of an array of `@register.type`, one list per element.
const REGISTER_ARRAY: &str = "register.array";
const REGISTER_TYPE: &str = "register.type";
/// An assignment `@register.object.@register.field = @register.value`.
const REGISTER_OBJECT: &str = "register.object";
const REGISTER_FIELD: &str = "register.field";
const REGISTER_VALUE: &str = "register.value";
/// The argument list of a call whose arguments may name functions.
pub(super) const ARGUMENTS: &str = "arguments";

/// Declarators that wrap the name of a field.
const WRAPPING_DECLARATORS: &[&str] = &[
    "pointer_declarator",
    "reference_declarator",
    "array_declarator",
    "attributed_declarator",
];

/// A registration before the definition it is written in is known.
pub(super) struct RegistrationCapture {
    /// Byte offset at which it is written.
    at: usize,
    target: RegisteredIn,
    value: RegisteredValue,
    line: u64,
}

/// The fields of the struct body captured as `@slots`.
pub(super) fn read_slots<'tree>(
    found: &QueryMatch<'_, 'tree>,
    names: &[&str],
    source: &Source<'tree>,
) -> Vec<FieldSlot> {
    let (Some(body), Some(owner)) = (
        captured_node(found, names, SLOTS),
        captured_node(found, names, SLOTS_OWNER),
    ) else {
        return Vec::new();
    };
    let owner = source.text(owner);
    let mut slots = Vec::new();
    let mut cursor = body.walk();
    for field in body.named_children(&mut cursor) {
        if field.kind() != "field_declaration" || is_static(field, source) {
            continue;
        }
        let mut declarators = field.walk();
        for declarator in field.children_by_field_name("declarator", &mut declarators) {
            if let Some((name, function_pointer)) = field_name(declarator, source) {
                slots.push(FieldSlot {
                    owner: owner.clone(),
                    index: u32::try_from(slots.len()).unwrap_or(u32::MAX),
                    name,
                    function_pointer,
                });
            }
        }
    }
    slots
}

/// The name a field declarator declares and whether it is a function
/// pointer; `None` for a method declared in a class body.
fn field_name<'tree>(
    declarator: tree_sitter::Node<'tree>,
    source: &Source<'tree>,
) -> Option<(String, bool)> {
    let mut node = declarator;
    let mut function_pointer = false;
    loop {
        match node.kind() {
            "field_identifier" | "identifier" => {
                return Some((source.text(node), function_pointer));
            }
            "function_declarator" => {
                let inner = node.child_by_field_name("declarator")?;
                // `void run();` declares a method; `void (*run)();` a field.
                if inner.kind() != "parenthesized_declarator" {
                    return None;
                }
                function_pointer = true;
                node = inner;
            }
            "parenthesized_declarator" => node = node.named_child(0)?,
            kind if WRAPPING_DECLARATORS.contains(&kind) => {
                node = node
                    .child_by_field_name("declarator")
                    .or_else(|| node.named_child(0))?;
            }
            _ => return None,
        }
    }
}

fn is_static<'tree>(field: tree_sitter::Node<'tree>, source: &Source<'tree>) -> bool {
    let mut cursor = field.walk();
    field
        .named_children(&mut cursor)
        .any(|child| child.kind() == "storage_class_specifier" && source.text(child) == "static")
}

/// The registrations of a match of `@register.*`.
pub(super) fn read_registrations<'tree>(
    extractor: &QueryExtractor,
    found: &QueryMatch<'_, 'tree>,
    names: &[&str],
    source: &Source<'tree>,
) -> Vec<RegistrationCapture> {
    if let Some(field) = captured_node(found, names, REGISTER_FIELD) {
        return read_assignment(extractor, found, names, field, source)
            .into_iter()
            .collect();
    }
    let Some(written) = captured_node(found, names, REGISTER_TYPE) else {
        return Vec::new();
    };
    let Some(struct_type) = struct_name(written, source) else {
        return Vec::new();
    };
    let lists: Vec<tree_sitter::Node<'tree>> =
        if let Some(array) = captured_node(found, names, REGISTER_ARRAY) {
            let mut cursor = array.walk();
            array
                .named_children(&mut cursor)
                .filter(|element| element.kind() == "initializer_list")
                .collect()
        } else {
            captured_node(found, names, REGISTER_LIST)
                .into_iter()
                .collect()
        };
    let mut found = Vec::new();
    for list in lists {
        read_initializer(&struct_type, list, source, &mut found);
    }
    found
}

/// The functions an initializer list of one value of `struct_type` stores.
fn read_initializer<'tree>(
    struct_type: &str,
    list: tree_sitter::Node<'tree>,
    source: &Source<'tree>,
    found: &mut Vec<RegistrationCapture>,
) {
    let mut cursor = list.walk();
    let mut position = Some(0u32);
    for element in list.named_children(&mut cursor) {
        if element.kind() == "comment" {
            continue;
        }
        let (slot, value) = if element.kind() == "initializer_pair" {
            // A positional value after a designated one continues from the
            // field designated, which is not known here.
            position = None;
            let designator = element.child_by_field_name("designator");
            let field = designator
                .filter(|d| d.kind() == "field_designator")
                .and_then(|d| d.named_child(0));
            match (field, element.child_by_field_name("value")) {
                (Some(field), Some(value)) => (Slot::Named(source.text(field)), value),
                _ => continue,
            }
        } else {
            let Some(index) = position else {
                continue;
            };
            position = Some(index + 1);
            (Slot::Index(index), element)
        };
        if let Some(value) = function_value(value, source) {
            found.push(RegistrationCapture {
                at: element.start_byte(),
                target: RegisteredIn::Initializer {
                    struct_type: struct_type.to_owned(),
                    slot,
                },
                value,
                line: element.start_position().row as u64 + 1,
            });
        }
    }
}

fn read_assignment<'tree>(
    extractor: &QueryExtractor,
    found: &QueryMatch<'_, 'tree>,
    names: &[&str],
    field: tree_sitter::Node<'tree>,
    source: &Source<'tree>,
) -> Option<RegistrationCapture> {
    let object = captured_node(found, names, REGISTER_OBJECT)?;
    let value = captured_node(found, names, REGISTER_VALUE)?;
    let object = extractor.object_path(object, source)?;
    let value = match function_value(value, source) {
        Some(function) => function,
        None if value.kind() == "field_expression" => RegisteredValue::Field {
            object: extractor.object_path(value.child_by_field_name("argument")?, source)?,
            field: source.text(value.child_by_field_name("field")?),
        },
        None => return None,
    };
    Some(RegistrationCapture {
        at: field.start_byte(),
        target: RegisteredIn::Assignment {
            object,
            field: source.text(field),
        },
        value,
        line: field.start_position().row as u64 + 1,
    })
}

/// An argument of the call starting at `call`.
pub(super) struct ArgumentCapture {
    pub(super) call: usize,
    pub(super) index: u32,
    pub(super) value: RegisteredValue,
}

/// The arguments of the call whose argument list is captured as
/// `@arguments` that may name a function.
pub(super) fn read_arguments<'tree>(
    found: &QueryMatch<'_, 'tree>,
    names: &[&str],
    source: &Source<'tree>,
) -> Vec<ArgumentCapture> {
    let Some(list) = captured_node(found, names, ARGUMENTS) else {
        return Vec::new();
    };
    let Some(call) = source.parent(list) else {
        return Vec::new();
    };
    let mut cursor = list.walk();
    list.named_children(&mut cursor)
        .filter(|argument| argument.kind() != "comment")
        .enumerate()
        .filter_map(|(index, argument)| {
            Some(ArgumentCapture {
                call: call.start_byte(),
                index: u32::try_from(index).ok()?,
                value: function_value(argument, source)?,
            })
        })
        .collect()
}

/// The function a value names (`f`, `&f`, `&View::worker`), or the
/// parameter of the enclosing function it names.
fn function_value<'tree>(
    value: tree_sitter::Node<'tree>,
    source: &Source<'tree>,
) -> Option<RegisteredValue> {
    match value.kind() {
        "identifier" => Some(match parameter_index(value, source) {
            Some(index) => RegisteredValue::Parameter { index },
            None => RegisteredValue::Function {
                name: source.text(value),
                qualifier: None,
            },
        }),
        "qualified_identifier" => {
            let (qualifiers, name) = unqualified(value, source)?;
            Some(RegisteredValue::Function {
                name: source.text(name),
                qualifier: qualifiers.last().cloned(),
            })
        }
        "pointer_expression" => {
            let is_address = value
                .child_by_field_name("operator")
                .is_some_and(|operator| source.text(operator) == "&");
            function_value(value.child_by_field_name("argument")?, source).filter(|_| is_address)
        }
        _ => None,
    }
}

/// The position of the parameter `name` names among those of the function
/// definition it is written in.
fn parameter_index<'tree>(name: tree_sitter::Node<'tree>, source: &Source<'tree>) -> Option<u32> {
    let mut node = name;
    let function = loop {
        node = source.parent(node)?;
        if node.kind() == "function_definition" {
            break node;
        }
    };
    let mut declarator = function.child_by_field_name("declarator")?;
    while declarator.kind() != "function_declarator" {
        declarator = declarator.child_by_field_name("declarator")?;
    }
    let parameters = declarator.child_by_field_name("parameters")?;
    let written = source.text(name);
    let mut cursor = parameters.walk();
    let position = parameters
        .named_children(&mut cursor)
        .filter(|parameter| parameter.kind() != "comment")
        .position(|parameter| {
            parameter
                .child_by_field_name("declarator")
                .and_then(|declarator| declared_name(declarator, source))
                .is_some_and(|declared| declared == written)
        })?;
    u32::try_from(position).ok()
}

/// The name a parameter's declarator declares (`cb` of `void (*cb)(int)`).
fn declared_name<'tree>(
    declarator: tree_sitter::Node<'tree>,
    source: &Source<'tree>,
) -> Option<String> {
    let mut node = declarator;
    loop {
        match node.kind() {
            "identifier" => return Some(source.text(node)),
            "parenthesized_declarator" => node = node.named_child(0)?,
            _ => {
                node = node
                    .child_by_field_name("declarator")
                    .or_else(|| node.named_child(0))?;
            }
        }
    }
}

/// The name of the struct a declaration's type names: `cmd` of
/// `struct cmd`, or the typedef itself.
fn struct_name<'tree>(written: tree_sitter::Node<'tree>, source: &Source<'tree>) -> Option<String> {
    match written.kind() {
        "struct_specifier" | "class_specifier" | "union_specifier" => written
            .child_by_field_name("name")
            .map(|name| source.text(name)),
        "type_identifier" | "qualified_identifier" | "template_type" => {
            let (_, name) = unqualified(written, source)?;
            Some(source.text(name))
        }
        _ => None,
    }
}

/// The registrations, each owned by the innermost definition it is
/// written in, or the file.
pub(super) fn owned(
    captured: Vec<RegistrationCapture>,
    nodes: &[Node],
    file: &NodeId,
) -> Vec<ctxgraph_core::graph::Registration> {
    captured
        .into_iter()
        .map(|registration| {
            let from = nodes
                .iter()
                .filter(|node| {
                    node.kind != NodeKind::File
                        && node.span.start_byte <= registration.at
                        && registration.at < node.span.end_byte
                })
                .min_by_key(|node| node.span.end_byte - node.span.start_byte)
                .map_or_else(|| file.clone(), |node| node.id.clone());
            ctxgraph_core::graph::Registration {
                from,
                target: registration.target,
                value: registration.value,
                line: registration.line,
            }
        })
        .collect()
}
