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

; Internal linkage: `static` at the top level.
(translation_unit
  [(function_definition (storage_class_specifier) @_static)
   (declaration (storage_class_specifier) @_static)] @local.file
  (#eq? @_static "static"))

; Variables and parameters, which shadow functions of their name.
(declaration
  declarator: [
    (identifier) @shadow.name
    (init_declarator declarator: (identifier) @shadow.name)
    (init_declarator declarator: (pointer_declarator declarator: (identifier) @shadow.name))
  ])

(function_definition
  declarator: (function_declarator
    parameters: (parameter_list
      (parameter_declaration
        declarator: [
          (identifier) @shadow.name
          (pointer_declarator declarator: (identifier) @shadow.name)
          (function_declarator
            declarator: (parenthesized_declarator
              (pointer_declarator declarator: (identifier) @shadow.name)))
        ]))))
