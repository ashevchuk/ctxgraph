; Additions to the grammar's tags query. A `@name` may be qualified or a
; template (`a::b::make<int>`): the extractor finds the name in it. Spelling
; the qualifiers out here instead makes the query take a second to compile.

(namespace_definition
  name: [(namespace_identifier) (nested_namespace_specifier)] @name) @definition.module

(alias_declaration
  name: (type_identifier) @name) @definition.type

(function_declarator
  declarator: [(destructor_name) (operator_name) (qualified_identifier)] @name) @definition.method

(operator_cast) @name @definition.method

(function_definition
  declarator: (qualified_identifier) @name) @definition.method

(preproc_function_def
  name: (identifier) @name) @definition.macro

(call_expression
  function: [(identifier) (qualified_identifier) (template_function)] @name
  (#not-match? @name "^(static|dynamic|const|reinterpret)_cast<")) @reference.call

(call_expression
  function: (field_expression
    field: [(field_identifier) (template_method)] @name)) @reference.call

(new_expression
  type: [(type_identifier) (qualified_identifier) (template_type)] @name) @reference.call

(base_class_clause
  [(type_identifier) (qualified_identifier) (template_type)] @name) @reference.implementation

(preproc_include
  path: (_) @name) @reference.import

; Every mention of a type. The extractor leaves out names that are being
; defined, declared without a body or already a more specific reference.
(type_identifier) @name @reference.type

(template_declaration
  parameters: (template_parameter_list
    [
      (type_parameter_declaration (type_identifier) @name)
      (optional_type_parameter_declaration name: (type_identifier) @name)
      (variadic_type_parameter_declaration (type_identifier) @name)
    ])) @local.type

; Variables, parameters and fields with the types they are declared with,
; or with the constructor that initializes them.
(declaration
  type: (_) @binding.type
  declarator: (_) @binding.name)

(parameter_declaration
  type: (_) @binding.type
  declarator: (_) @binding.name)

(optional_parameter_declaration
  type: (_) @binding.type
  declarator: (_) @binding.name)

(field_declaration
  type: (_) @binding.type
  declarator: (_) @binding.name)

(declaration
  type: (placeholder_type_specifier)
  declarator: (init_declarator
    declarator: (_) @binding.name
    value: [
      (call_expression
        function: [(identifier) (qualified_identifier) (template_function) (field_expression)] @binding.value)
      (new_expression type: (_) @binding.value)
    ]))

; What functions return and type aliases stand for.
(function_definition
  type: (_) @type_of.type
  declarator: (_) @type_of.function)

(declaration
  type: (_) @type_of.type
  declarator: [
    (function_declarator)
    (pointer_declarator)
    (reference_declarator)
  ] @type_of.function)

(field_declaration
  type: (_) @type_of.type
  declarator: [
    (function_declarator)
    (pointer_declarator)
    (reference_declarator)
  ] @type_of.function)

(type_definition
  type: (_) @type_of.type
  declarator: (_) @type_of.alias)

(alias_declaration
  name: (type_identifier) @type_of.alias
  type: (type_descriptor) @type_of.type)

; Internal linkage: an anonymous namespace, and `static` outside a class.
(namespace_definition !name) @local.file

; The extractor leaves out what lies in a class body.
([(function_definition (storage_class_specifier) @_static)
  (declaration (storage_class_specifier) @_static)] @local.file
 (#eq? @_static "static"))

; Variables and parameters, which shadow functions of their name.
(declaration
  declarator: [
    (identifier) @shadow.name
    (init_declarator declarator: (identifier) @shadow.name)
    (init_declarator declarator: (pointer_declarator declarator: (identifier) @shadow.name))
    (array_declarator declarator: (identifier) @shadow.name)
    (init_declarator declarator: (array_declarator declarator: (identifier) @shadow.name))
    (init_declarator declarator: (reference_declarator (identifier) @shadow.name))
  ])

; Parameters, also of functions returning a pointer, whose declarator
; wraps the parameter list.
(parameter_declaration
  declarator: [
    (identifier) @shadow.name
    (pointer_declarator declarator: (identifier) @shadow.name)
    (reference_declarator (identifier) @shadow.name)
    (function_declarator
      declarator: (parenthesized_declarator
        (pointer_declarator declarator: (identifier) @shadow.name)))
  ])

(lambda_expression
  declarator: (abstract_function_declarator
    parameters: (parameter_list
      (parameter_declaration
        declarator: [
          (identifier) @shadow.name
          (reference_declarator (identifier) @shadow.name)
        ]))))

; The variable of a loop: of the type written, or with `auto` an element of
; what the loop goes over.
(for_range_loop
  type: (_) @binding.type
  declarator: (_) @binding.name)

(for_range_loop
  type: (placeholder_type_specifier)
  declarator: [
    (identifier) @binding.name
    (reference_declarator (identifier) @binding.name)
  ]
  right: (_) @binding.element)

(for_range_loop
  type: (placeholder_type_specifier)
  declarator: [
    (structured_binding_declarator . (identifier) @binding.name . (identifier) .)
    (reference_declarator
      (structured_binding_declarator . (identifier) @binding.name . (identifier) .))
  ]
  right: (_) @binding.key_of)

(for_range_loop
  type: (placeholder_type_specifier)
  declarator: [
    (structured_binding_declarator . (identifier) . (identifier) @binding.name .)
    (reference_declarator
      (structured_binding_declarator . (identifier) . (identifier) @binding.name .))
  ]
  right: (_) @binding.value_of)

; Functions named as values: passed, assigned or written in an
; initializer, with `&` or without.
(argument_list
  [(identifier) @name
   (qualified_identifier) @name
   (pointer_expression operator: "&" argument: [(identifier) (qualified_identifier)] @name)] @reference.uses)

(initializer_list
  [(identifier) @name
   (qualified_identifier) @name
   (pointer_expression operator: "&" argument: [(identifier) (qualified_identifier)] @name)] @reference.uses)

(initializer_pair
  value: [(identifier) @name
          (qualified_identifier) @name
          (pointer_expression operator: "&" argument: [(identifier) (qualified_identifier)] @name)] @reference.uses)

(init_declarator
  value: [(identifier) @name
          (qualified_identifier) @name
          (pointer_expression operator: "&" argument: [(identifier) (qualified_identifier)] @name)] @reference.uses)

(assignment_expression
  right: [(identifier) @name
          (qualified_identifier) @name
          (pointer_expression operator: "&" argument: [(identifier) (qualified_identifier)] @name)] @reference.uses)

; Calls whose callee no name tells (of a member: taken from a variable or
; field, not from what a call returns): through a pointer variable, or of an
; element of an array or map of functions.
(call_expression
  function: (parenthesized_expression
    (pointer_expression argument: (identifier) @name))) @dynamic.variable

(call_expression
  function: (subscript_expression
    argument: [(identifier) (field_expression) (qualified_identifier)] @name
    indices: (subscript_argument_list . (_) @dynamic.key))) @dynamic.member

; The fields of struct bodies in order, under the struct's name and the
; typedef naming it, and the functions and fields stored in fields.
(struct_specifier
  name: (type_identifier) @slots.owner
  body: (field_declaration_list) @slots)

(type_definition
  type: (struct_specifier
    body: (field_declaration_list) @slots)
  declarator: (type_identifier) @slots.owner)

(class_specifier
  name: (type_identifier) @slots.owner
  body: (field_declaration_list) @slots)

(declaration
  type: (_) @register.type
  declarator: (init_declarator
    declarator: (identifier)
    value: (initializer_list) @register.list))

(declaration
  type: (_) @register.type
  declarator: (init_declarator
    declarator: (array_declarator)
    value: (initializer_list) @register.array))

(assignment_expression
  left: (field_expression
    argument: (_) @register.object
    field: (field_identifier) @register.field)
  right: (_) @register.value)

; Arguments of calls, which may pass a callback on to a function that
; stores it in a field.
(call_expression
  arguments: (argument_list) @arguments)
