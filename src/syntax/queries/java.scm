; Additions after the upstream Java query, which ranks earlier patterns first,
; so its type, method, and constructor captures keep precedence.
(binary_integer_literal) @number

((identifier) @constant
 (#match? @constant "^_*[A-Z]$"))
