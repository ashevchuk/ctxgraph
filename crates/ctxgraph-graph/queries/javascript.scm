; Additions to the grammar's tags query.

(import_statement
  source: (string) @name) @reference.import

(class_heritage
  (identifier) @name) @reference.implementation

(field_definition
  property: (property_identifier) @name
  value: [(arrow_function) (function_expression)]) @definition.method
