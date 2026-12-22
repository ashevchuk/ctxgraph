; Additions to the grammar's tags query.

(import_statement
  source: (string) @name) @reference.import

(class_heritage
  (identifier) @name) @reference.implementation

(field_definition
  property: (property_identifier) @name
  value: [(arrow_function) (function_expression)]) @definition.method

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

(variable_declarator
  name: (identifier) @binding.name
  value: [
    (call_expression
      function: [(identifier) (member_expression)] @binding.value)
    (await_expression
      (call_expression
        function: [(identifier) (member_expression)] @binding.value))
  ])

; Variables and parameters, which shadow functions of their name.
(variable_declarator name: (identifier) @shadow.name)

(arrow_function parameter: (identifier) @shadow.name)

(formal_parameters
  [
    (identifier) @shadow.name
    (assignment_pattern left: (identifier) @shadow.name)
  ])

; The grammar's tags query leaves constructors out; their bodies and
; parameters belong to them, not to the class.
(method_definition
  name: (property_identifier) @name
  (#eq? @name "constructor")) @definition.method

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

(jsx_expression (identifier) @name @reference.uses)

(jsx_expression
  (member_expression
    object: (this)
    property: (property_identifier) @name) @reference.uses)

; Calls whose callee no name tells (of a member: taken from a variable or
; field, not from what a call returns): of a computed member.
(call_expression
  function: (subscript_expression
    object: [(identifier) (member_expression) (this)] @name
    index: (_) @dynamic.key)) @dynamic.member
