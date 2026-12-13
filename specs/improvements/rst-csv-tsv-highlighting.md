# Improvement Spec — reStructuredText, CSV, and TSV highlighting

**Branch** — `enhance/syntax-highlighting`, based on `main` at `0265183`.
**Release** — The user requested patch release `0.1.5` from `0.1.4`.

## Current behavior and scope

Auto treats reStructuredText, CSV, and TSV files as plain text. Add all three
to the bundled languages described in
[Stage 07](../features/001_initial_mvp/07_syntax_highlighting.md).
Keep the existing worker limits, failure handling, and theme behavior.

## Acceptance criteria

- A1. Auto detects `.rst`, `.rest`, `.csv`, and `.tsv` regardless of ASCII
  case. Users can choose reStructuredText, CSV, or TSV from **Language…**.
  The IDs `rst`, `csv`, and `tsv` work in associations, fence aliases, and
  custom queries.
- A2. reStructuredText colors section titles, emphasis, strong emphasis,
  inline literals, comments, directive names, and references. Ordinary prose
  keeps its terminal color.
- A3. CSV uses commas and TSV uses tabs as separators. Both highlight
  separators, quoted fields, numeric fields, and Boolean fields. Quoted fields
  can contain separators, doubled quotes, and newlines. Blank rows, empty
  fields, LF and CRLF records, and a final row without a newline are supported.
  Unquoted text fields keep their terminal color. Plain TSV fields may contain
  literal quotes.
- A4. The grammars ship with the executable and work offline through the
  existing worker. The packaged crate includes all build inputs and requires
  no grammar generation. Document detection and built-in styles in the README.

## Implementation

reStructuredText uses `tree-sitter-rst-next` 0.3.1, whose external scanner
correctly restores its indentation stack. CSV and TSV share a grammar
definition and highlighting query. Both generated C parsers use ABI 14.
Regenerate each with Tree-sitter CLI 0.27.2 using
`tree-sitter generate --abi 14 --output <output-dir> <format>/grammar.js`
from `src/syntax/grammars/delimited`. Copy each `parser.c` into its format
directory and the shared header into `tree_sitter/` if it changed.

## Validation record

- A1–A3. On macOS arm64 with Rust 1.100.0, the new worker and terminal
  checks failed on the base implementation and passed with the new grammars.
  The worker tests cover structural reStructuredText markup, mixed line
  endings, empty fields, Unicode, doubled and literal quotes, multiline
  fields, end-of-file records, and Markdown fences with a custom query.
  The terminal test checks case-insensitive filename detection, visible
  colors, and manual selection for all three formats.
- A3–A4. Independent review found a TSV literal-quote issue. A regression
  fixture reproduced it and passed after the grammar fix. The reviewer
  verified that regenerated parsers and the shared header matched the
  checked-in files byte for byte and that both parsers passed strict Clang
  C11 checks. The reviewer found no remaining issues.
- A4. The macOS arm64 workspace suite passed with four test threads and
  controlling terminal access. Sandboxed runs denied that access to
  existing piped-input tests. The normal suite leaves the ignored stress
  checks disabled. Linux was outside local validation.
- A4. Formatting and all-target Clippy with warnings denied passed.
  Cargo built the packaged `0.1.5` crate offline. The manifest and lockfile
  both report `0.1.5`.
