//! Calls through C and C++ function pointers (design 5.16): a call of a
//! field no definition is named after links to the functions stored in
//! that field of the object's struct.

use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use ctxgraph_core::graph::{
    EdgeKind, FieldSlot, Node, Receiver, RegisteredIn, RegisteredValue, Resolution, Slot,
};
use rusqlite::Row;

use super::{
    Definitions, Place, Resolver, StoredReference, owner_part, qualified_name_in, type_name,
};

/// The origin of the edges of calls through function pointers.
pub(super) const FUNCTION_POINTER: &str = "function-pointer";
/// Fields stored from other fields are followed this deep (`a->f = b->g`).
const MAX_FIELD_STEPS: usize = 2;
/// Callbacks passed on from parameter to parameter are followed this deep
/// (a wrapper handing its callback to the function that stores it).
const MAX_PARAMETER_STEPS: usize = 2;

/// A row of `registrations` and the file it is in.
#[derive(Clone)]
pub(super) struct StoredRegistration {
    pub(super) path: String,
    pub(super) source: String,
    pub(super) line: u64,
    pub(super) target: RegisteredIn,
    pub(super) value: RegisteredValue,
}

impl StoredRegistration {
    pub(super) const COLUMNS: &str = "rf.path, g.src, g.line, g.struct_type, g.object, g.field, \
         g.idx, g.value_name, g.value_qualifier, g.value_object, g.value_field, g.value_param";
    pub(super) const COLUMN_COUNT: usize = 12;

    /// Reads [`Self::COLUMNS`]; `None` for a row of no known shape.
    pub(super) fn from_row(row: &Row<'_>) -> rusqlite::Result<Option<Self>> {
        let struct_type: Option<String> = row.get(3)?;
        let object: Option<String> = row.get(4)?;
        let field: Option<String> = row.get(5)?;
        let index: Option<u32> = row.get(6)?;
        let target = match (struct_type, object, field, index) {
            (Some(struct_type), None, Some(field), _) => RegisteredIn::Initializer {
                struct_type,
                slot: Slot::Named(field),
            },
            (Some(struct_type), None, None, Some(index)) => RegisteredIn::Initializer {
                struct_type,
                slot: Slot::Index(index),
            },
            (None, Some(object), Some(field), _) => RegisteredIn::Assignment { object, field },
            _ => return Ok(None),
        };
        let value_object: Option<String> = row.get(9)?;
        let value_field: Option<String> = row.get(10)?;
        let value = match (value_object, value_field) {
            (Some(object), Some(field)) => RegisteredValue::Field { object, field },
            _ => match value_from_row(row, 7, 11)? {
                Some(value) => value,
                None => return Ok(None),
            },
        };
        Ok(Some(Self {
            path: row.get(0)?,
            source: row.get(1)?,
            line: row.get(2)?,
            target,
            value,
        }))
    }

    /// The columns of `registrations` other than `file_id`, `src` and
    /// `line` that store `target` and `value`.
    pub(super) fn columns_of(
        target: &RegisteredIn,
        value: &RegisteredValue,
    ) -> RegistrationColumns {
        let (struct_type, object, field, index) = match target {
            RegisteredIn::Initializer {
                struct_type,
                slot: Slot::Named(field),
            } => (Some(struct_type.clone()), None, Some(field.clone()), None),
            RegisteredIn::Initializer {
                struct_type,
                slot: Slot::Index(index),
            } => (Some(struct_type.clone()), None, None, Some(*index)),
            RegisteredIn::Assignment { object, field } => {
                (None, Some(object.clone()), Some(field.clone()), None)
            }
        };
        let (value_object, value_field) = match value {
            RegisteredValue::Field { object, field } => (Some(object.clone()), Some(field.clone())),
            _ => (None, None),
        };
        let (value_name, value_qualifier, value_param) = value_columns(value);
        RegistrationColumns {
            struct_type,
            object,
            field,
            index,
            value_name,
            value_qualifier,
            value_object,
            value_field,
            value_param,
        }
    }

    fn place(&self) -> Place<'_> {
        Place {
            path: Path::new(&self.path),
            scope: qualified_name_in(&self.source),
            line: self.line,
        }
    }
}

/// The columns of `registrations` that store a registration's target and
/// value.
pub(super) struct RegistrationColumns {
    pub(super) struct_type: Option<String>,
    pub(super) object: Option<String>,
    pub(super) field: Option<String>,
    pub(super) index: Option<u32>,
    pub(super) value_name: Option<String>,
    pub(super) value_qualifier: Option<String>,
    pub(super) value_object: Option<String>,
    pub(super) value_field: Option<String>,
    pub(super) value_param: Option<u32>,
}

/// The `value_name, value_qualifier, value_param` columns of a function or
/// parameter value.
pub(super) fn value_columns(
    value: &RegisteredValue,
) -> (Option<String>, Option<String>, Option<u32>) {
    match value {
        RegisteredValue::Function { name, qualifier } => {
            (Some(name.clone()), qualifier.clone(), None)
        }
        RegisteredValue::Parameter { index } => (None, None, Some(*index)),
        RegisteredValue::Field { .. } => (None, None, None),
    }
}

/// Reads `value_name, value_qualifier` from column `first` and
/// `value_param` from column `parameter`; `None` for neither a function nor
/// a parameter.
fn value_from_row(
    row: &Row<'_>,
    first: usize,
    parameter: usize,
) -> rusqlite::Result<Option<RegisteredValue>> {
    let name: Option<String> = row.get(first)?;
    let parameter: Option<u32> = row.get(parameter)?;
    Ok(match (name, parameter) {
        (Some(name), None) => Some(RegisteredValue::Function {
            name,
            qualifier: row.get(first + 1)?,
        }),
        (None, Some(index)) => Some(RegisteredValue::Parameter { index }),
        _ => None,
    })
}

/// A row of `call_arguments`: the call, as a reference at its place, and
/// the function or parameter it passes.
#[derive(Clone)]
pub(super) struct StoredCallArgument {
    pub(super) call: StoredReference,
    pub(super) index: u32,
    pub(super) value: RegisteredValue,
}

impl StoredCallArgument {
    pub(super) const COLUMNS: &str = "rf.path, a.src, a.line, a.callee, a.receiver, a.qualifier, \
         a.idx, a.value_name, a.value_qualifier, a.value_param";
    pub(super) const COLUMN_COUNT: usize = 10;

    /// Reads [`Self::COLUMNS`]; `None` for a row of no known shape.
    pub(super) fn from_row(row: &Row<'_>) -> rusqlite::Result<Option<Self>> {
        let Some(value) = value_from_row(row, 7, 9)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            call: StoredReference {
                path: row.get(0)?,
                source: row.get(1)?,
                line: row.get(2)?,
                name: row.get(3)?,
                kind: EdgeKind::Calls,
                receiver: Receiver::from_name(&row.get::<_, String>(4)?),
                qualifier: row.get(5)?,
            },
            index: row.get(6)?,
            value,
        }))
    }
}

/// The registrations of a language family, by the field they fill.
#[derive(Default)]
pub(super) struct FieldCalls {
    rows: Vec<StoredRegistration>,
    by_field: HashMap<String, Vec<usize>>,
}

impl std::fmt::Debug for FieldCalls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FieldCalls")
            .field("registrations", &self.rows.len())
            .field("fields", &self.by_field.len())
            .finish()
    }
}

impl FieldCalls {
    /// Names each positional registration's field from its struct's slots.
    pub(super) fn new<D: Definitions>(
        definitions: &D,
        family: &str,
    ) -> ctxgraph_core::Result<Self> {
        let rows = definitions.registrations(family)?;
        let mut by_field: HashMap<String, Vec<usize>> = HashMap::new();
        let mut slots: HashMap<String, Vec<FieldSlot>> = HashMap::new();
        for (index, row) in rows.iter().enumerate() {
            let fields = match &row.target {
                RegisteredIn::Initializer {
                    slot: Slot::Named(field),
                    ..
                }
                | RegisteredIn::Assignment { field, .. } => vec![field.clone()],
                RegisteredIn::Initializer {
                    struct_type,
                    slot: Slot::Index(at),
                } => {
                    let name = type_name(struct_type);
                    if !slots.contains_key(name) {
                        slots.insert(name.to_owned(), definitions.slots_of(name, family)?);
                    }
                    let mut named: Vec<String> = slots[name]
                        .iter()
                        .filter(|slot| slot.index == *at)
                        .map(|slot| slot.name.clone())
                        .collect();
                    named.dedup();
                    named
                }
            };
            for field in fields {
                by_field.entry(field).or_default().push(index);
            }
        }
        Ok(Self { rows, by_field })
    }

    /// The fields a function of this name may be stored in, directly or
    /// through another field.
    pub(super) fn fields_holding(&self, function: &str) -> Vec<String> {
        let mut fields: Vec<String> = self
            .by_field
            .iter()
            .filter(|(_, rows)| {
                rows.iter().any(|&index| match &self.rows[index].value {
                    RegisteredValue::Function { name, .. } => name == function,
                    RegisteredValue::Field { .. } | RegisteredValue::Parameter { .. } => true,
                })
            })
            .map(|(field, _)| field.clone())
            .collect();
        fields.sort();
        fields
    }

    /// Whether some registration fills a field of this name.
    pub(super) fn fills(&self, field: &str) -> bool {
        self.by_field.contains_key(field)
    }
}

/// What a call through a field links to.
pub(super) enum ThroughField {
    Targets(Vec<Node>),
    /// More functions than a reference may link to, all of them.
    Ambiguous(Vec<Node>),
}

fn same_struct(a: &str, b: &str) -> bool {
    type_name(a) == type_name(b)
}

impl<D: Definitions> Resolver<'_, D> {
    pub(super) fn field_calls(&mut self, family: &str) -> ctxgraph_core::Result<Arc<FieldCalls>> {
        if let Some(calls) = self.field_calls.get(family) {
            return Ok(Arc::clone(calls));
        }
        // Built from every registration of the family, so shared by the
        // resolvers of one store: a path search makes one per node.
        let calls = if let Some(calls) = self.definitions.shared_field_calls(family)? {
            calls
        } else {
            let calls = Arc::new(FieldCalls::new(self.definitions, family)?);
            self.definitions
                .share_field_calls(family, Arc::clone(&calls))?;
            calls
        };
        self.field_calls
            .insert(family.to_owned(), Arc::clone(&calls));
        Ok(calls)
    }

    /// The functions a call through a field of its object's struct links
    /// to; `None` for a reference that is no such call or whose field
    /// nothing fills.
    pub(super) fn through_field(
        &mut self,
        reference: &StoredReference,
        family: &str,
    ) -> ctxgraph_core::Result<Option<ThroughField>> {
        if reference.kind != EdgeKind::Calls {
            return Ok(None);
        }
        let calls = self.field_calls(family)?;
        if !calls.fills(&reference.name) {
            return Ok(None);
        }
        let scope = qualified_name_in(&reference.source);
        let owners = match reference.object() {
            Some(object) => {
                let place = Place {
                    path: Path::new(&reference.path),
                    scope,
                    line: reference.line,
                };
                let (types, _) = self.value_types(place, object, family, 0)?;
                if types.is_empty() {
                    self.only_struct_with(&calls, &reference.name, family)?
                } else {
                    types
                }
            }
            // `this->paint()` or `paint()` in a method: a field of its class.
            None if matches!(
                reference.receiver,
                Receiver::Enclosing | Receiver::NameOrMember
            ) =>
            {
                match owner_part(scope) {
                    Some(owner) => vec![owner.to_owned()],
                    None => return Ok(None),
                }
            }
            None => return Ok(None),
        };
        let mut targets = Vec::new();
        self.field_targets(&calls, &owners, &reference.name, family, 0, &mut targets)?;
        Ok(match targets.len() {
            0 => None,
            n if n > self.rules.max_candidates => Some(ThroughField::Ambiguous(targets)),
            _ => Some(ThroughField::Targets(targets)),
        })
    }

    /// The one struct with a field of this name written as a function
    /// pointer or filled by an initializer; none where there are several.
    fn only_struct_with(
        &self,
        calls: &FieldCalls,
        field: &str,
        family: &str,
    ) -> ctxgraph_core::Result<Vec<String>> {
        let mut owners: Vec<String> = self
            .definitions
            .slots_named(field, family)?
            .into_iter()
            .filter(|slot| slot.function_pointer)
            .map(|slot| slot.owner)
            .collect();
        for &index in calls.by_field.get(field).into_iter().flatten() {
            if let RegisteredIn::Initializer { struct_type, .. } = &calls.rows[index].target {
                owners.push(type_name(struct_type).to_owned());
            }
        }
        owners.sort();
        owners.dedup();
        Ok(if owners.len() == 1 {
            owners
        } else {
            Vec::new()
        })
    }

    /// Adds the functions stored in `field` of any of `owners` to `out`.
    fn field_targets(
        &mut self,
        calls: &FieldCalls,
        owners: &[String],
        field: &str,
        family: &str,
        depth: usize,
        out: &mut Vec<Node>,
    ) -> ctxgraph_core::Result<()> {
        for &index in calls.by_field.get(field).into_iter().flatten() {
            let row = &calls.rows[index];
            let filled = match &row.target {
                RegisteredIn::Initializer { struct_type, .. } => {
                    owners.iter().any(|owner| same_struct(owner, struct_type))
                }
                RegisteredIn::Assignment { object, .. } => {
                    let (types, _) = self.value_types(row.place(), object, family, 0)?;
                    types
                        .iter()
                        .any(|written| owners.iter().any(|owner| same_struct(owner, written)))
                }
            };
            if !filled {
                continue;
            }
            match &row.value {
                RegisteredValue::Function { name, qualifier } => {
                    for node in self.registered_function(row, name, qualifier.as_deref(), family)? {
                        if !out.iter().any(|known| known.id == node.id) {
                            out.push(node);
                        }
                    }
                }
                RegisteredValue::Field { object, field } if depth < MAX_FIELD_STEPS => {
                    let (types, _) = self.value_types(row.place(), object, family, 0)?;
                    self.field_targets(calls, &types, field, family, depth + 1, out)?;
                }
                RegisteredValue::Field { .. } => {}
                RegisteredValue::Parameter { index } => {
                    let source = row.source.clone();
                    for node in self.parameter_targets(&source, *index, family, 0)?.iter() {
                        if !out.iter().any(|known| known.id == node.id) {
                            out.push(node.clone());
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// The functions the calls of `function` (a node id) pass as its
    /// parameter at `index`, followed through callers passing a parameter
    /// of their own on.
    fn parameter_targets(
        &mut self,
        function: &str,
        index: u32,
        family: &str,
        depth: usize,
    ) -> ctxgraph_core::Result<Rc<Vec<Node>>> {
        let key = (function.to_owned(), index, family.to_owned());
        if let Some(done) = self.parameter_targets.get(&key) {
            return Ok(Rc::clone(done));
        }
        // A callback passed back to where it came from adds nothing.
        self.parameter_targets
            .insert(key.clone(), Rc::new(Vec::new()));
        let name = type_name(qualified_name_in(function)).to_owned();
        let mut out: Vec<Node> = Vec::new();
        for argument in self.definitions.call_arguments(&name, index, family)? {
            let candidates = self.definitions.candidates_named(&name, family)?;
            let calls_function = match self.resolve(&argument.call, family, &candidates)? {
                Resolution::Targets(targets) => targets.iter().any(|t| t.id.0 == function),
                Resolution::Unresolved | Resolution::Ambiguous { .. } => false,
            };
            if !calls_function {
                continue;
            }
            let found = match &argument.value {
                RegisteredValue::Function { name, qualifier } => {
                    let place = &argument.call;
                    self.function_at(
                        &place.path,
                        &place.source,
                        place.line,
                        name,
                        qualifier.as_deref(),
                        family,
                    )?
                }
                RegisteredValue::Parameter { index } if depth < MAX_PARAMETER_STEPS => {
                    let caller = argument.call.source.clone();
                    self.parameter_targets(&caller, *index, family, depth + 1)?
                        .as_ref()
                        .clone()
                }
                RegisteredValue::Parameter { .. } | RegisteredValue::Field { .. } => Vec::new(),
            };
            for node in found {
                if !out.iter().any(|known| known.id == node.id) {
                    out.push(node);
                }
            }
        }
        let out = Rc::new(out);
        self.parameter_targets.insert(key, Rc::clone(&out));
        Ok(out)
    }

    /// The functions a registered name means where it was registered, as a
    /// `uses` reference written there would link to.
    fn registered_function(
        &mut self,
        row: &StoredRegistration,
        name: &str,
        qualifier: Option<&str>,
        family: &str,
    ) -> ctxgraph_core::Result<Vec<Node>> {
        self.function_at(&row.path, &row.source, row.line, name, qualifier, family)
    }

    /// The functions `name` means at a place, as a `uses` reference
    /// written there would link to.
    fn function_at(
        &mut self,
        path: &str,
        source: &str,
        line: u64,
        name: &str,
        qualifier: Option<&str>,
        family: &str,
    ) -> ctxgraph_core::Result<Vec<Node>> {
        let reference = StoredReference {
            source: source.to_owned(),
            name: name.to_owned(),
            kind: EdgeKind::Uses,
            path: path.to_owned(),
            receiver: if qualifier.is_some() {
                Receiver::None
            } else {
                Receiver::NameOrMember
            },
            qualifier: qualifier.map(str::to_owned),
            line,
        };
        let candidates = self.definitions.candidates_named(name, family)?;
        Ok(match self.resolve(&reference, family, &candidates)? {
            Resolution::Targets(targets) => targets.into_iter().cloned().collect(),
            Resolution::Unresolved | Resolution::Ambiguous { .. } => Vec::new(),
        })
    }
}
