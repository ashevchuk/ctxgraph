; Additions to the JavaScript and TypeScript tags queries.

(import_statement
  source: (string) @name) @reference.import

(class_declaration
  name: (type_identifier) @name) @definition.class

(extends_clause
  value: (identifier) @name) @reference.implementation

(implements_clause
  (type_identifier) @name) @reference.implementation

(internal_module
  name: (identifier) @name) @definition.module
