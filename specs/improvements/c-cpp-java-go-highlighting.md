# Improvement Spec — C, C++, Java, and Go highlighting

**Branch** — `claude/adoring-heisenberg-x9q28l` (the session's assigned
branch, standing in for `enhance/c-cpp-java-go-highlighting`), based on `main`
at `66f2158`.
**Release** — The user requested patch release `0.2.1` from `0.2.0`.
Development builds use `0.2.1-dev.N` until final approval.

## Current behavior and scope

Auto treats C, C++, Java, and Go sources as plain text. Add all four to the
bundled languages described in
[Stage 07](../features/001_initial_mvp/07_syntax_highlighting.md). Keep the
existing worker limits, failure handling, and theme behavior.

Viewing binary files is a separate proposal recorded under
[Binary viewing](#binary-viewing-proposal). It is not in scope until the user
approves a direction.

## Acceptance criteria

- A1. Auto detects these extensions regardless of ASCII case. Users can choose
  each language from **Language…**. The IDs work in associations, fence
  aliases, and custom queries.

  | Language | ID | Extensions |
  | --- | --- | --- |
  | C | `c` | `.c`, `.h` |
  | C++ | `cpp` | `.cpp`, `.cc`, `.cxx`, `.c++`, `.hpp`, `.hh`, `.hxx`, `.h++` |
  | Java | `java` | `.java` |
  | Go | `go` | `.go` |

  `.h` defaults to C. Users who want C++ headers map `h = "cpp"` in
  `[files.extensions]`.
- A2. C and C++ color comments, strings and character literals, escapes,
  numbers, keywords, preprocessor directives, types, function names at
  declarations and calls, fields, Boolean and null constants, and
  upper-case identifiers as constants. Member calls such as `s.run()` color
  `run` as a function, and plain field accesses color the field as a property.
  C++ also colors its own keywords, `auto`, `nullptr`, `this`, raw strings,
  qualified and template function names, and methods declared in a class.
  C keeps `auto` as a storage-class keyword.
- A3. Java colors comments, strings, characters, escapes, numbers, keywords,
  types, class and constructor names, method declarations and invocations,
  annotations, Boolean and null literals, and upper-case constants.
- A4. Go colors comments, strings, runes, escapes, numbers, keywords,
  operators, types, function and method declarations, calls including method
  and built-in calls, fields, and `true`, `false`, `nil`, and `iota`. Method
  names in declarations and calls color as functions, not properties.
- A5. Plain local identifiers keep their terminal color in all four languages.
- A6. The grammars ship with the executable and work offline through the
  existing worker. They come from the upstream crates `tree-sitter-c` 0.24.2,
  `tree-sitter-cpp` 0.23.4, `tree-sitter-java` 0.23.5, and `tree-sitter-go`
  0.25.0, each pinned exactly like the other grammars. Document detection and
  IDs in the README.

## Implementation

- Built-in queries rank captures on one node by query order, earliest first.
  Existing languages additionally let properties win ties. C, C++, Java, and Go
  opt out of that rule so method names can outrank the generic field capture.
  Their queries list specific patterns before generic ones.
- The upstream C++ query only extends the C query. ede ships its own ordered
  `c-family.scm`, shared by both grammars, plus `c.scm` and `cpp.scm` for
  tokens that exist in only one grammar. C++ compiles `cpp.scm` before
  `c-family.scm`. Java and Go use the upstream queries unchanged.
- Each built-in query is assembled from a list of parts. The JSON and CSS
  additions move from a separate match into those lists.
- Language codes on the worker protocol are positions in the registration list.
  The new languages follow TSV, so the Markdown inline query code moves from 16
  to 20.

## Binary viewing (proposal)

Status: open for discussion. Nothing below is approved.

Today, opening a file containing NUL bytes fails with "Cannot open binary
file", and invalid UTF-8 reports an unsupported encoding.

Recommended direction:

- Offer **Open as Hex** and **Open as Strings** when an open fails as binary
  or non-UTF-8, and from the file picker for any file.
- Generate both views natively in Rust instead of running `xxd` or `strings`.
  `xxd` ships with Vim and `strings` with binutils, and neither is guaranteed on
  macOS without developer tools or on minimal Linux images.
- Hex uses the `xxd` layout: an eight-digit hex offset, sixteen bytes per row
  in two-byte groups, and an ASCII gutter with `.` for non-printable bytes.
- Strings follows `strings -t x -n 4`: printable ASCII runs of at least four
  bytes, each prefixed with its hex offset.
- Both views are read-only derived documents. Saving writes the derived text
  only through **Save As** to a new path; it never writes back to the source.
- Both views are generated through the existing streaming ingestion path,
  inheriting its size caps, cancellation, and preview behavior. A hex dump is
  about 4.2 times the source size, so a 2 GiB source cap allows roughly a
  480 MiB binary.
- A bundled `hexdump` pseudo-language can color offsets, byte groups, and the
  ASCII gutter.
- Tab Details and the status bar name the view mode. Sessions restore the mode
  with the tab.

Open questions:

1. Release: this adds menus, a picker option, a new document kind, and session
   state. That exceeds a patch. Ship it as a separate improvement at `0.3.0`,
   or keep it in `0.2.1`?
2. Trigger: offer a prompt on failure, add explicit picker options, add a
   command-line flag such as `ede --hex FILE`, or some combination?
3. Strings: ASCII only, or also UTF-8 and UTF-16LE runs, like `strings -e l`?
   What is the default minimum length?
4. Size: is the existing 2 GiB derived-text cap acceptable, or should hex view
   render rows on demand from the file? On-demand rendering has no size limit
   but needs separate Find support.
5. Editing: is a read-only view sufficient, or is byte editing in hex view a
   later goal?

## Validation record

Pending.
