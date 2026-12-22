; Additions to the grammar's tags query.

(call_expression
  function: (identifier) @name) @reference.call

(call_expression
  function: (field_expression
    field: (field_identifier) @name)) @reference.call

(preproc_include
  path: (_) @name) @reference.import

(preproc_function_def
  name: (identifier) @name) @definition.macro

; `uint32_t LV_ATTR name(void) { ... }` after another definition: the
; parser ends a declaration after the attribute macro and reads the name
; as the type of a definition whose declarator is the parameter list.
(translation_unit
  (function_definition
    type: (type_identifier) @name
    declarator: (parenthesized_declarator)) @definition.function)

; Every mention of a type. The extractor leaves out names that are being
; defined, declared without a body or already a more specific reference.
(type_identifier) @name @reference.type

; Variables, parameters and fields with the types they are declared with.
(declaration
  type: (_) @binding.type
  declarator: (_) @binding.name)

(parameter_declaration
  type: (_) @binding.type
  declarator: (_) @binding.name)

(field_declaration
  type: (_) @binding.type
  declarator: (_) @binding.name)

; What functions return and type aliases stand for.
(function_definition
  type: (_) @type_of.type
  declarator: (_) @type_of.function)

(declaration
  type: (_) @type_of.type
  declarator: [
    (function_declarator)
    (pointer_declarator)
  ] @type_of.function)

(field_declaration
  type: (_) @type_of.type
  declarator: [
    (function_declarator)
    (pointer_declarator)
  ] @type_of.function)

(type_definition
  type: (_) @type_of.type
  declarator: (_) @type_of.alias)

; Internal linkage: `static` wherever it is written.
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
  ])

; Parameters, also of functions returning a pointer, whose declarator
; wraps the parameter list.
(parameter_declaration
  declarator: [
    (identifier) @shadow.name
    (pointer_declarator declarator: (identifier) @shadow.name)
    (function_declarator
      declarator: (parenthesized_declarator
        (pointer_declarator declarator: (identifier) @shadow.name)))
  ])

; Functions named as values: passed, assigned or written in an
; initializer, with `&` or without.
(argument_list
  [(identifier) @name
   (pointer_expression operator: "&" argument: (identifier) @name)] @reference.uses)

(initializer_list
  [(identifier) @name
   (pointer_expression operator: "&" argument: (identifier) @name)] @reference.uses)

(initializer_pair
  value: [(identifier) @name
          (pointer_expression operator: "&" argument: (identifier) @name)] @reference.uses)

(init_declarator
  value: [(identifier) @name
          (pointer_expression operator: "&" argument: (identifier) @name)] @reference.uses)

(assignment_expression
  right: [(identifier) @name
          (pointer_expression operator: "&" argument: (identifier) @name)] @reference.uses)

; Calls whose callee no name tells (of a member: taken from a variable or
; field, not from what a call returns): through a pointer variable, or of an
; element of an array of functions.
(call_expression
  function: (parenthesized_expression
    (pointer_expression argument: (identifier) @name))) @dynamic.variable

(call_expression
  function: (subscript_expression
    argument: [(identifier) (field_expression)] @name
    index: (_) @dynamic.key)) @dynamic.member

; The fields of struct bodies in order, under the struct's name and the
; typedef naming it, and the functions and fields stored in fields.
(struct_specifier
  name: (type_identifier) @slots.owner
  body: (field_declaration_list) @slots)

(type_definition
  type: (struct_specifier
    body: (field_declaration_list) @slots)
  declarator: (type_identifier) @slots.owner)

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
