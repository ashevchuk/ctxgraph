; Additions to the grammar's tags query.

; Methods in `impl Type` blocks are named `Type::method`.
(impl_item
  type: (type_identifier) @name) @scope.impl

(impl_item
  type: (generic_type
    type: (type_identifier) @name)) @scope.impl

(call_expression
  function: (scoped_identifier
    name: (identifier) @name)) @reference.call

(use_declaration
  argument: (scoped_identifier
    name: (identifier) @name)) @reference.import

(use_declaration
  argument: (identifier) @name) @reference.import

(use_declaration
  argument: (scoped_use_list
    list: (use_list
      (identifier) @name))) @reference.import
