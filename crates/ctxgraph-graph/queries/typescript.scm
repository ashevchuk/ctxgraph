; Additions to the JavaScript and TypeScript tags queries.

(import_statement
  source: (string) @name) @reference.import

(class_declaration
  name: (type_identifier) @name) @definition.class

(extends_clause
  value: (identifier) @name) @reference.implementation

(implements_clause
  [(type_identifier) (generic_type)] @name) @reference.implementation

(extends_type_clause
  [(type_identifier) (generic_type)] @name) @reference.implementation

(internal_module
  name: (identifier) @name) @definition.module

(enum_declaration
  name: (identifier) @name) @definition.enum

(type_alias_declaration
  name: (type_identifier) @name) @definition.type

(public_field_definition
  name: (property_identifier) @name
  value: [(arrow_function) (function_expression)]) @definition.method

; Every mention of a type; the grammar's query sees only those directly
; after a colon. The extractor leaves out names that are being defined or
; already a more specific reference.
(type_identifier) @name @reference.type

(_
  type_parameters: (type_parameters
    (type_parameter
      name: (type_identifier) @name))) @local.type

; An object with functions, or a function called at once, under a name.
(variable_declarator
  name: (identifier) @name
  value: [
    (object (method_definition))
    (object (pair value: [(arrow_function) (function_expression)]))
    (call_expression function: (parenthesized_expression [(function_expression) (arrow_function)]))
    (parenthesized_expression (call_expression function: (function_expression)))
  ]) @definition.module

((assignment_expression
  left: (member_expression
    object: (identifier) @_global
    property: (property_identifier) @name)
  right: [
    (object (method_definition))
    (object (pair value: [(arrow_function) (function_expression)]))
    (call_expression function: (parenthesized_expression [(function_expression) (arrow_function)]))
    (parenthesized_expression (call_expression function: (function_expression)))
  ]) @definition.module
  (#any-of? @_global "window" "globalThis" "self" "global"))

; A name for a member of something else.
(variable_declarator
  name: (identifier) @name
  value: (member_expression
    object: [(identifier) (member_expression)] @alias.object
    property: (property_identifier) @alias.property)) @local.alias

(variable_declarator
  name: (object_pattern
    (shorthand_property_identifier_pattern) @name)
  value: [(identifier) (member_expression)] @alias.object) @local.alias

(variable_declarator
  name: (object_pattern
    (pair_pattern
      key: (property_identifier) @alias.property
      value: (identifier) @name))
  value: [(identifier) (member_expression)] @alias.object) @local.alias

; Variables and fields with the class constructed for them.
(variable_declarator
  name: (identifier) @binding.name
  value: (new_expression
    constructor: (_) @binding.value))

(assignment_expression
  left: (identifier) @binding.name
  right: (new_expression
    constructor: (_) @binding.value))

(assignment_expression
  left: (member_expression
    object: (this)
    property: (property_identifier) @binding.field)
  right: (new_expression
    constructor: (_) @binding.value))

; Variables, parameters and fields with the types they are declared with.
(variable_declarator
  name: (identifier) @binding.name
  type: (type_annotation (_) @binding.type))

(required_parameter
  pattern: (identifier) @binding.name
  type: (type_annotation (_) @binding.type))

(optional_parameter
  pattern: (identifier) @binding.name
  type: (type_annotation (_) @binding.type))

(public_field_definition
  name: (property_identifier) @binding.name
  type: (type_annotation (_) @binding.type))

; `constructor(private store: Store)` declares a field.
(required_parameter
  (accessibility_modifier)
  pattern: (identifier) @binding.field
  type: (type_annotation (_) @binding.type))

(variable_declarator
  name: (identifier) @binding.name
  value: [
    (call_expression
      function: [(identifier) (member_expression)] @binding.value)
    (await_expression
      (call_expression
        function: [(identifier) (member_expression)] @binding.value))
  ])

; What functions return and type aliases stand for.
(function_declaration
  name: (identifier) @type_of.function
  return_type: (type_annotation (_) @type_of.type))

(function_signature
  name: (identifier) @type_of.function
  return_type: (type_annotation (_) @type_of.type))

(method_definition
  name: (property_identifier) @type_of.function
  return_type: (type_annotation (_) @type_of.type))

(method_signature
  name: (property_identifier) @type_of.function
  return_type: (type_annotation (_) @type_of.type))

(type_alias_declaration
  name: (type_identifier) @type_of.alias
  value: (_) @type_of.type)

; Variables and parameters, which shadow functions of their name.
(variable_declarator name: (identifier) @shadow.name)

(arrow_function parameter: (identifier) @shadow.name)

(required_parameter pattern: (identifier) @shadow.name)

(optional_parameter pattern: (identifier) @shadow.name)

; The variable of a loop, an element of what the loop goes over.
(for_in_statement
  left: (identifier) @binding.name
  operator: "of"
  right: (_) @binding.element)

; The grammar's tags query leaves constructors out; their bodies and
; parameters belong to them, not to the class.
(method_definition
  name: (property_identifier) @name
  (#eq? @name "constructor")) @definition.method

(for_in_statement
  left: (array_pattern . (identifier) @binding.name . (_) .)
  operator: "of"
  right: (_) @binding.key_of)

(for_in_statement
  left: (array_pattern . (_) . (identifier) @binding.name .)
  operator: "of"
  right: (_) @binding.value_of)

; Functions named as values: passed, assigned or written in an object or
; array. Of members only the enclosing object's (`this.onClick`): another
; object's property is far more often data than a method.
(arguments (identifier) @name @reference.uses)

(arguments
  (member_expression
    object: (this)
    property: (property_identifier) @name) @reference.uses)

(pair value: (identifier) @name @reference.uses)

(pair
  value: (member_expression
    object: (this)
    property: (property_identifier) @name) @reference.uses)

(shorthand_property_identifier) @name @reference.uses

(assignment_expression right: (identifier) @name @reference.uses)

(assignment_expression
  right: (member_expression
    object: (this)
    property: (property_identifier) @name) @reference.uses)

(variable_declarator value: (identifier) @name @reference.uses)

(array (identifier) @name @reference.uses)

; `this.onClick.bind(this)`
(call_expression
  function: (member_expression
    object: (member_expression
      object: (this)
      property: (property_identifier) @name)
    property: (property_identifier) @_bind)
  (#eq? @_bind "bind")) @reference.uses

; Calls whose callee no name tells (of a member: taken from a variable or
; field, not from what a call returns): of a computed member.
(call_expression
  function: (subscript_expression
    object: [(identifier) (member_expression) (this)] @name
    index: (_) @dynamic.key)) @dynamic.member
