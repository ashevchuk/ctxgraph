; Additions to the JavaScript and TypeScript tags queries.

(import_statement
  source: (string) @name) @reference.import

(class_declaration
  name: (type_identifier) @name) @definition.class

(extends_clause
  value: (identifier) @name) @reference.implementation

(implements_clause
  [
    (type_identifier) @name
    (generic_type name: (type_identifier) @name)
  ]) @reference.implementation

(extends_type_clause
  [
    (type_identifier) @name
    (generic_type name: (type_identifier) @name)
  ]) @reference.implementation

(internal_module
  name: (identifier) @name) @definition.module

(enum_declaration
  name: (identifier) @name) @definition.enum

(type_alias_declaration
  name: (type_identifier) @name) @definition.type

(public_field_definition
  name: (property_identifier) @name
  value: [(arrow_function) (function_expression)]) @definition.method

; The grammar's query sees a type only directly after a colon.
(type_annotation
  (generic_type
    name: (type_identifier) @name)) @reference.type

(array_type
  [(type_identifier) @name (generic_type name: (type_identifier) @name)]) @reference.type

(union_type
  [(type_identifier) @name (generic_type name: (type_identifier) @name)]) @reference.type

(intersection_type
  [(type_identifier) @name (generic_type name: (type_identifier) @name)]) @reference.type

(tuple_type
  [(type_identifier) @name (generic_type name: (type_identifier) @name)]) @reference.type

(readonly_type
  [(type_identifier) @name (generic_type name: (type_identifier) @name)]) @reference.type

(parenthesized_type
  [(type_identifier) @name (generic_type name: (type_identifier) @name)]) @reference.type

(index_type_query
  [(type_identifier) @name (generic_type name: (type_identifier) @name)]) @reference.type

(lookup_type
  [(type_identifier) @name (generic_type name: (type_identifier) @name)]) @reference.type

(conditional_type
  [(type_identifier) @name (generic_type name: (type_identifier) @name)]) @reference.type

(type_arguments
  [(type_identifier) @name (generic_type name: (type_identifier) @name)]) @reference.type

(constraint
  [(type_identifier) @name (generic_type name: (type_identifier) @name)]) @reference.type

(default_type
  [(type_identifier) @name (generic_type name: (type_identifier) @name)]) @reference.type

(as_expression
  [(type_identifier) @name (generic_type name: (type_identifier) @name)]) @reference.type

(satisfies_expression
  [(type_identifier) @name (generic_type name: (type_identifier) @name)]) @reference.type

(type_predicate
  type: [(type_identifier) @name (generic_type name: (type_identifier) @name)]) @reference.type

(function_type
  return_type: [(type_identifier) @name (generic_type name: (type_identifier) @name)]) @reference.type

(type_alias_declaration
  value: [(type_identifier) @name (generic_type name: (type_identifier) @name)]) @reference.type

(nested_type_identifier
  name: (type_identifier) @name) @reference.type
