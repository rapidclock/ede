// Shared Tree-sitter grammar for comma- and tab-delimited records.
module.exports = function delimited(name, separator, unquotedField) {
  return grammar({
    name,
    extras: () => [],
    rules: {
      document: $ => seq(
        repeat(seq(optional($.record), /\r?\n/)),
        optional($.record),
      ),
      record: $ => choice(
        $.field,
        seq(optional($.field), repeat1(seq($.delimiter, optional($.field)))),
      ),
      delimiter: () => separator,
      field: $ => choice($.quoted_field, $.unquoted_field),
      quoted_field: () => token(seq('"', repeat(choice(/[^"]/, '""')), '"')),
      unquoted_field: () => unquotedField,
    },
  });
};
