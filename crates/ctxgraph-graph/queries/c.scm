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
