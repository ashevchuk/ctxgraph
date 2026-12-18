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
      (call_expression function: (_) @binding.value)
      (new_expression type: (_) @binding.value)
    ]))
