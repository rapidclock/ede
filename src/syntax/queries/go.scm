; Additions after the upstream Go query.

; Keys in literals of struct and named types are field names. Map and slice
; literals are excluded because their keys are ordinary expressions.
(composite_literal
  type: [(struct_type) (type_identifier) (qualified_type) (generic_type)]
  body: (literal_value
    (keyed_element
      key: (literal_element
        (identifier) @property))))

["&^" "&^="] @operator
