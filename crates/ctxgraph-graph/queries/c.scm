; Additions to the grammar's tags query.

(call_expression
  function: (identifier) @name) @reference.call

(call_expression
  function: (field_expression
    field: (field_identifier) @name)) @reference.call

(preproc_include
  path: (_) @name) @reference.import
