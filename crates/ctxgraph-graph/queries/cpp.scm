; Additions to the grammar's tags query.

(namespace_definition
  name: (namespace_identifier) @name) @definition.module

(alias_declaration
  name: (type_identifier) @name) @definition.type

(function_declarator
  declarator: [(destructor_name) (operator_name)] @name) @definition.method

; Members defined outside their class, through up to three qualifiers.
(function_declarator
  declarator: (qualified_identifier
    scope: [(namespace_identifier) @local.scope (template_type name: (type_identifier) @local.scope)]
    name: [(identifier) (destructor_name) (operator_name)] @name)) @definition.method

(function_declarator
  declarator: (qualified_identifier
    scope: [(namespace_identifier) @local.scope (template_type name: (type_identifier) @local.scope)]
    name: (qualified_identifier
    scope: [(namespace_identifier) @local.scope (template_type name: (type_identifier) @local.scope)]
    name: [(identifier) (destructor_name) (operator_name)] @name))) @definition.method

(function_declarator
  declarator: (qualified_identifier
    scope: [(namespace_identifier) @local.scope (template_type name: (type_identifier) @local.scope)]
    name: (qualified_identifier
    scope: [(namespace_identifier) @local.scope (template_type name: (type_identifier) @local.scope)]
    name: (qualified_identifier
    scope: [(namespace_identifier) @local.scope (template_type name: (type_identifier) @local.scope)]
    name: [(identifier) (destructor_name) (operator_name)] @name)))) @definition.method

(call_expression
  function: (identifier) @name) @reference.call

(call_expression
  function: (field_expression
    field: (field_identifier) @name)) @reference.call

(call_expression
  function: (template_function
    name: (identifier) @name)
  (#not-match? @name "^(static|dynamic|const|reinterpret)_cast$")) @reference.call

(call_expression
  function: (field_expression
    field: (template_method
      name: (field_identifier) @name))) @reference.call

; Calls and constructions through up to three qualifiers; whatever lies in
; `std` is not the project's.
(call_expression
  function: (qualified_identifier
    scope: (_)? @_scope
    name: [(identifier) @name (template_function name: (identifier) @name)])
  (#not-eq? @_scope "std")) @reference.call

(call_expression
  function: (qualified_identifier
    scope: (_)? @_scope
    name: (qualified_identifier
    scope: (_)
    name: [(identifier) @name (template_function name: (identifier) @name)]))
  (#not-eq? @_scope "std")) @reference.call

(call_expression
  function: (qualified_identifier
    scope: (_)? @_scope
    name: (qualified_identifier
    scope: (_)
    name: (qualified_identifier
    scope: (_)
    name: [(identifier) @name (template_function name: (identifier) @name)])))
  (#not-eq? @_scope "std")) @reference.call

(new_expression
  type: [(type_identifier) @name (template_type name: (type_identifier) @name)]) @reference.call

(new_expression
  type: (qualified_identifier
    scope: (_)? @_scope
    name: [(type_identifier) @name (template_type name: (type_identifier) @name)])
  (#not-eq? @_scope "std")) @reference.call

(new_expression
  type: (qualified_identifier
    scope: (_)? @_scope
    name: (qualified_identifier
    scope: (_)
    name: [(type_identifier) @name (template_type name: (type_identifier) @name)]))
  (#not-eq? @_scope "std")) @reference.call

(new_expression
  type: (qualified_identifier
    scope: (_)? @_scope
    name: (qualified_identifier
    scope: (_)
    name: (qualified_identifier
    scope: (_)
    name: [(type_identifier) @name (template_type name: (type_identifier) @name)])))
  (#not-eq? @_scope "std")) @reference.call

(base_class_clause
  (type_identifier) @name) @reference.implementation

(base_class_clause
  (template_type
    name: (type_identifier) @name)) @reference.implementation

(base_class_clause
  (qualified_identifier
    scope: (_)? @_scope
    name: [(type_identifier) @name (template_type name: (type_identifier) @name)])
  (#not-eq? @_scope "std")) @reference.implementation

(preproc_include
  path: (_) @name) @reference.import
