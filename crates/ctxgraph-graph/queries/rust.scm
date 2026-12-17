; Additions to the grammar's tags query.

; Methods in `impl Type` blocks are named `Type::method`.
(impl_item
  type: (type_identifier) @name) @scope.impl

(impl_item
  type: (generic_type
    type: [
      (type_identifier) @name
      (scoped_type_identifier name: (type_identifier) @name)
    ])) @scope.impl

(impl_item
  type: (scoped_type_identifier
    name: (type_identifier) @name)) @scope.impl

(impl_item
  type: (reference_type
    type: [
      (type_identifier) @name
      (generic_type type: (type_identifier) @name)
    ])) @scope.impl

(call_expression
  function: (scoped_identifier
    path: (_)? @_path
    name: (identifier) @name)
  (#not-match? @_path "^(std|core|alloc)(::|$)")) @reference.call

; What a macro is given is not parsed; a name before parentheses is a call.
(token_tree
  (identifier) @name
  .
  (token_tree) @_arguments
  (#match? @_arguments "^\\(")) @reference.call

(use_declaration
  argument: (scoped_identifier
    name: (identifier) @name)) @reference.import

(use_declaration
  argument: (identifier) @name) @reference.import

(use_declaration
  argument: (scoped_use_list
    list: (use_list
      (identifier) @name))) @reference.import
