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
  template function names, qualified function names and destructors up to
  three scopes deep, and methods declared in a class. C keeps `auto` as a
  storage-class keyword. Macro bodies after `#define` are opaque preprocessor
  text in the grammar and keep their terminal color.
- A3. Java colors comments, strings, characters, escapes, numbers, keywords,
  types, class and constructor names, method declarations and invocations,
  annotations, Boolean and null literals, and upper-case constants.
- A4. Go colors comments, strings, runes, escapes, numbers, keywords,
  operators, types, function and method declarations, calls including method
  and built-in calls, fields, and `true`, `false`, `nil`, and `iota`. Method
  names in declarations and calls color as functions, not properties.
- A5. Plain local identifiers keep their terminal color in all four languages.
  Java has no field or operator captures apart from the annotation `@`, so
  Java fields and operators also keep their terminal color.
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

## Known limitations

These come from the upstream grammars and queries, which are used unchanged
for Java and Go. They are accepted for this release.

- C: `goto` labels use the `markup` color, as Rust lifetimes do. Some compiler
  extensions such as `__extension__` and `__thread` are uncolored.
  `_Static_assert` and `typeof` color as functions, and `_Thread_local` as a
  type.
- C++: qualified names nested more than three scopes deep are uncolored.
  `export module` and `import` misparse and color as types.
- Java: record names, `@interface` names, and scoped annotations such as
  `@org.Foo` are uncolored.
- Go: interface method elements color as properties. Explicitly instantiated
  generic calls such as `Map[int, string](nil)` color the function as a type.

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
  inheriting its cancellation and preview behavior. A hex dump is about 4.25
  times the source size (68 bytes per 16). Ordinary opens have no derived-text
  cap today, so this design needs one. Reusing the 2 GiB per-source cap for
  live captures would allow roughly a 480 MiB binary.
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
4. Size: is a 2 GiB derived-text cap acceptable, or should hex view
   render rows on demand from the file? On-demand rendering has no size limit
   but needs separate Find support.
5. Editing: is a read-only view sufficient, or is byte editing in hex view a
   later goal?

## Validation record

Environment: Linux x86_64 container, Rust 1.100.0, debug builds. macOS and
release builds were not run for this change.

- A1. `tests/terminal.rs` `new_syntax_formats_are_detected_and_selectable`
  opens `lib.H`, `Lib.HPP`, `widget.Cc`, `Main.JAVA`, and `main.Go`. It checks
  the detected language in Tab Details, the keyword color on screen, and manual
  selection from **Language…**. `header_association_selects_cpp` maps `h` to
  `cpp` in `highlighting.toml`, and `widget.h` opens as C++ with `class` colored.
  `tests/highlighting.rs` `markdown_fences_use_c_family_java_and_go` covers the
  fence aliases `C`, `c++`, `java`, and `go`, plus a custom Go query. The unit
  test `language_picker_preserves_target_and_focus_through_resize` now expects
  Go as the last picker entry.
- A2. `c_highlights_declarations_calls_fields_and_literals` and
  `cpp_highlights_classes_methods_and_qualified_names` assert each listed
  category, including member calls versus field accesses, the lower-case
  `nullptr` through the null-literal pattern, a three-scope call, and
  out-of-class destructors two and three scopes deep.
- A3. `java_highlights_types_methods_annotations_and_literals` passes.
- A4. `go_highlights_methods_builtins_and_literals` passes, including `Scale`
  as a function at its declaration and call.
- A5. Each language test asserts that plain identifiers are uncolored.
- A6. `installed_worker_highlights_all_bundled_languages` runs the installed
  executable's worker for all 19 languages and checks that native allocations
  stay in the worker arena. `Cargo.toml` pins all four crates exactly, and the
  lockfile agrees. A review copy listed the new `.scm` files in
  `cargo package --list`.
- Before the change, the new worker tests failed because the worker rejected
  the unknown language codes.
- Mutation: changing `query_order_decides` to return `false` failed the C, C++,
  and Go tests. They colored `run`, `draw`, and `Scale` as properties. Restoring
  the earlier `cpp.scm` failed the new three-scope and destructor assertions.
- Independent review read `REVIEW.md` and found no high-severity issues. It
  reported README overstatement for Java, shallow C++ qualified names and
  destructors, a weak `NULL` assertion, doc-comment wording, and an inaccurate
  cap claim in the proposal. All are fixed above. Its re-review found only
  that destructors stopped at two scopes; a three-scope pattern and test now
  cover them. It recorded the upstream gaps
  listed under Known limitations.
- `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, and
  `cargo test --workspace -- --test-threads=4` passed. Ignored stress and
  desktop-clipboard tests stayed disabled, as in the normal suite.
- Version: `0.2.1-dev.1` in the manifest and lockfile. Finalizing to `0.2.1`
  awaits explicit approval.

Status: highlighting is complete pending human review. The binary-viewing
proposal needs a direction from the user before any work begins.
