(delimiter) @separator
(quoted_field) @string

((unquoted_field) @number
  (#match? @number "^[+-]?([0-9]+([.][0-9]*)?|[.][0-9]+)([eE][+-]?[0-9]+)?$"))

((unquoted_field) @constant
  (#match? @constant "(?i)^(true|false)$"))
