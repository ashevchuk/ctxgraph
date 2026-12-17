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
