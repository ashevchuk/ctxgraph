; Additions to the grammar's tags query.

; Methods in `impl Type` blocks are named `Type::method`.
(impl_item
  type: (type_identifier) @name) @scope.impl

(impl_item
  type: (generic_type
    type: [
      (type_identifier) @name
      (scoped_type_identifier name: (type_identifier) @name)
    ])) @scope.impl

(impl_item
  type: (scoped_type_identifier
    name: (type_identifier) @name)) @scope.impl

(impl_item
  type: (reference_type
    type: [
      (type_identifier) @name
      (generic_type type: (type_identifier) @name)
    ])) @scope.impl

(call_expression
  function: (scoped_identifier
    path: (_)? @_path
    name: (identifier) @name)
  (#not-match? @_path "^(std|core|alloc)(::|$)")) @reference.call

; What a macro is given is not parsed; a name before parentheses is a call.
(token_tree
  (identifier) @name
  .
  (token_tree) @_arguments
  (#match? @_arguments "^\\(")) @reference.call

(use_declaration
  argument: (scoped_identifier
    name: (identifier) @name)) @reference.import

(use_declaration
  argument: (identifier) @name) @reference.import

(use_declaration
  argument: (scoped_use_list
    list: (use_list
      (identifier) @name))) @reference.import

; Variables, parameters and fields with the types they are declared with,
; or with the type whose function or literal makes them.
(let_declaration
  pattern: (identifier) @binding.name
  type: (_) @binding.type)

(parameter
  pattern: (identifier) @binding.name
  type: (_) @binding.type)

(field_declaration
  name: (field_identifier) @binding.name
  type: (_) @binding.type)

(let_declaration
  pattern: (identifier) @binding.name
  value: (call_expression
    function: (scoped_identifier
      path: (_) @binding.value)))

(let_declaration
  pattern: (identifier) @binding.name
  value: (struct_expression
    name: (_) @binding.value))

(let_declaration
  pattern: (identifier) @binding.name
  value: (try_expression
    (call_expression
      function: (scoped_identifier
        path: (_) @binding.value))))

(let_declaration
  pattern: (identifier) @binding.name
  value: [
    (call_expression
      function: [(identifier) (field_expression)] @binding.value)
    (try_expression
      (call_expression
        function: (field_expression) @binding.value))
  ])

(let_declaration
  pattern: (identifier) @binding.name
  value: (try_expression
    (call_expression
      function: (identifier) @binding.value)))

; What functions return and type aliases stand for.
(function_item
  name: (identifier) @type_of.function
  return_type: (_) @type_of.type)

(function_signature_item
  name: (identifier) @type_of.function
  return_type: (_) @type_of.type)

(type_item
  name: (type_identifier) @type_of.alias
  type: (_) @type_of.type)

; Type parameters, which name no type outside their item.
(_
  type_parameters: (type_parameters
    (type_parameter
      name: (type_identifier) @name))) @local.type

; Variables and parameters, which shadow functions of their name.
(let_declaration pattern: (identifier) @shadow.name)

(parameter pattern: (identifier) @shadow.name)

(closure_parameters (identifier) @shadow.name)

; The variable of a loop, an element of what the loop goes over.
(for_expression
  pattern: (identifier) @binding.name
  value: (_) @binding.element)

(for_expression
  pattern: (tuple_pattern . (identifier) @binding.name . (_) .)
  value: (_) @binding.key_of)

(for_expression
  pattern: (tuple_pattern . (_) . (identifier) @binding.name .)
  value: (_) @binding.value_of)
