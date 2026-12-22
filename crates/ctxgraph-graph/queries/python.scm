; Additions to the grammar's tags query.

(import_statement
  name: (dotted_name) @name) @reference.import

(import_statement
  name: (aliased_import
    name: (dotted_name) @name)) @reference.import

(import_from_statement
  module_name: (dotted_name) @name) @reference.import

(class_definition
  superclasses: (argument_list
    (identifier) @name)) @reference.implementation

; Variables, parameters and attributes with the types they are annotated
; with, or with the class called to make them.
(typed_parameter
  (identifier) @binding.name
  type: (type) @binding.type)

(typed_default_parameter
  name: (identifier) @binding.name
  type: (type) @binding.type)

(assignment
  left: (identifier) @binding.name
  type: (type) @binding.type)

(assignment
  left: (attribute
    object: (identifier) @_object
    attribute: (identifier) @binding.field)
  type: (type) @binding.type
  (#any-of? @_object "self" "cls"))

(assignment
  left: (identifier) @binding.name
  right: (call
    function: [(identifier) (attribute)] @binding.value))

(assignment
  left: (attribute
    object: (identifier) @_object
    attribute: (identifier) @binding.field)
  right: (call
    function: [(identifier) (attribute)] @binding.value)
  (#any-of? @_object "self" "cls"))

; What functions return.
(function_definition
  name: (identifier) @type_of.function
  return_type: (type) @type_of.type)

; Variables and parameters, which shadow functions of their name.
(parameters
  [
    (identifier) @shadow.name
    (typed_parameter (identifier) @shadow.name)
    (default_parameter name: (identifier) @shadow.name)
    (typed_default_parameter name: (identifier) @shadow.name)
  ])

(lambda_parameters (identifier) @shadow.name)

(assignment left: (identifier) @shadow.name)

; Modules imported under another name, which calls on that name mean.
(import_statement
  name: (aliased_import
    name: (dotted_name) @module.name
    alias: (identifier) @module.alias))

(import_from_statement
  module_name: (dotted_name) @module.from
  name: (aliased_import
    name: (dotted_name) @module.name
    alias: (identifier) @module.alias))

; The variable of a loop, an element of what the loop goes over.
(for_statement
  left: (identifier) @binding.name
  right: (_) @binding.element)

(for_statement
  left: [
    (pattern_list . (identifier) @binding.name . (_) .)
    (tuple_pattern . (identifier) @binding.name . (_) .)
  ]
  right: (_) @binding.key_of)

(for_statement
  left: [
    (pattern_list . (_) . (identifier) @binding.name .)
    (tuple_pattern . (_) . (identifier) @binding.name .)
  ]
  right: (_) @binding.value_of)

; Functions named as values: passed, assigned or written in a collection.
; Of members only the enclosing object's (`self.on_click`): another
; object's attribute is far more often data than a bound method.
(call arguments: (argument_list (identifier) @name @reference.uses))

(call
  arguments: (argument_list
    (keyword_argument value: (identifier) @name) @reference.uses))

(call
  arguments: (argument_list
    (attribute
      object: (identifier) @_object
      attribute: (identifier) @name) @reference.uses)
  (#any-of? @_object "self" "cls"))

(call
  arguments: (argument_list
    (keyword_argument
      value: (attribute
        object: (identifier) @_object
        attribute: (identifier) @name)) @reference.uses)
  (#any-of? @_object "self" "cls"))

(assignment right: (identifier) @name @reference.uses)

(assignment
  right: (attribute
    object: (identifier) @_object
    attribute: (identifier) @name) @reference.uses
  (#any-of? @_object "self" "cls"))

(list (identifier) @name @reference.uses)

(tuple (identifier) @name @reference.uses)

(set (identifier) @name @reference.uses)

(pair value: (identifier) @name @reference.uses)

; Calls whose callee no name tells (of a member: taken from a variable or
; field, not from what a call returns): of an element of a dict or list, and
; getattr, called or not.
(call
  function: (subscript
    value: [(identifier) (attribute)] @name
    subscript: (_) @dynamic.key)) @dynamic.member

(call
  function: (identifier) @_getattr
  arguments: (argument_list . (_) @name . (_) @dynamic.key)
  (#eq? @_getattr "getattr")) @dynamic.getattr
