; C++ highlighting, compiled before c-family.scm so these patterns win ties on
; the same node.

; Cast and type-identification operators parse as calls; keep them keywords.
((identifier) @keyword
 (#any-of? @keyword
  "static_cast" "dynamic_cast" "const_cast" "reinterpret_cast" "typeid"))

((namespace_identifier) @type
 (#match? @type "^[A-Z]"))
(auto) @type

(this) @variable.builtin
(raw_string_literal) @string

[
  "catch"
  "class"
  "co_await"
  "co_return"
  "co_yield"
  "concept"
  "consteval"
  "constinit"
  "decltype"
  "delete"
  "explicit"
  "final"
  "friend"
  "mutable"
  "namespace"
  "noexcept"
  "new"
  "operator"
  "override"
  "private"
  "protected"
  "public"
  "requires"
  "static_assert"
  "template"
  "throw"
  "try"
  "typename"
  "using"
  "virtual"
] @keyword

["<=>" ".*" "->*"] @operator
["and" "and_eq" "bitand" "bitor" "compl" "not" "not_eq" "or" "or_eq" "xor" "xor_eq"] @operator
