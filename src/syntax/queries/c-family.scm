; Shared C and C++ highlighting. Patterns name only nodes and tokens that both
; grammars define. When captures cover the same node, the earlier pattern wins,
; so specific patterns precede generic ones.

; Functions outrank the generic field and constant captures on the same node.
(call_expression
  function: (identifier) @function)
(call_expression
  function: (field_expression
    field: (field_identifier) @function))
(call_expression
  function: (parenthesized_expression
    (identifier) @function))
(call_expression
  function: (parenthesized_expression
    (field_expression
      field: (field_identifier) @function)))
(function_declarator
  declarator: (identifier) @function)
(function_declarator
  declarator: (parenthesized_declarator
    (identifier) @function))
(preproc_function_def
  name: (identifier) @function)

(field_identifier) @property

((identifier) @constant
 (#match? @constant "^[A-Z][A-Z\\d_]*$"))
[(true) (false) (null)] @constant

[(type_identifier) (primitive_type) (sized_type_specifier)] @type

(statement_identifier) @label

(escape_sequence) @string.escape
[(string_literal) (system_lib_string) (char_literal)] @string
(number_literal) @number

(comment) @comment

[
  "#define"
  "#elif"
  "#elifdef"
  "#elifndef"
  "#else"
  "#endif"
  "#if"
  "#ifdef"
  "#ifndef"
  "#include"
  (preproc_directive)
] @keyword

[
  "_Alignas"
  "_Alignof"
  "_Atomic"
  "_Generic"
  "_Noreturn"
  "__attribute__"
  "__declspec"
  "alignas"
  "alignof"
  "asm"
  "break"
  "case"
  "const"
  "constexpr"
  "continue"
  "default"
  "defined"
  "do"
  "else"
  "enum"
  "extern"
  "for"
  "goto"
  "if"
  "inline"
  "noreturn"
  "offsetof"
  "register"
  "restrict"
  "return"
  "sizeof"
  "static"
  "struct"
  "switch"
  "thread_local"
  "typedef"
  "union"
  "volatile"
  "while"
] @keyword

[
  "!"
  "!="
  "%"
  "%="
  "&"
  "&&"
  "&="
  "*"
  "*="
  "+"
  "++"
  "+="
  "-"
  "--"
  "-="
  "->"
  "/"
  "/="
  "<"
  "<<"
  "<<="
  "<="
  "="
  "=="
  ">"
  ">="
  ">>"
  ">>="
  "?"
  "^"
  "^="
  "|"
  "|="
  "||"
  "~"
] @operator
