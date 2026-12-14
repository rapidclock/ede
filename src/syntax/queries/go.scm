; Additions after the upstream Go query.

; Keys in literals of struct and named types are field names. Explicit map,
; slice, and array literals are excluded because their keys are ordinary
; expressions. A named map, slice, or array type is indistinguishable from a
; named struct here, so an identifier key in its literal also colors as a
; property; the spec records this limitation.
(composite_literal
  type: [(struct_type) (type_identifier) (qualified_type) (generic_type)]
  body: (literal_value
    (keyed_element
      key: (literal_element
        (identifier) @property))))

["&^" "&^="] @operator
