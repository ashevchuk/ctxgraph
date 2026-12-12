; Additions to the grammar's tags query.

(import_statement
  name: (dotted_name) @name) @reference.import

(import_statement
  name: (aliased_import
    name: (dotted_name) @name)) @reference.import

(import_from_statement
  module_name: (dotted_name) @name) @reference.import

(class_definition
  superclasses: (argument_list
    (identifier) @name)) @reference.implementation
