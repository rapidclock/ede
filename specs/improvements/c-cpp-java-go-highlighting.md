# Improvement Spec — C, C++, Java, and Go highlighting

**Branch** — `claude/adoring-heisenberg-x9q28l` (the session's assigned
branch, standing in for `enhance/c-cpp-java-go-highlighting`), based on `main`
at `66f2158`.
**Release** — The user requested patch release `0.2.1` from `0.2.0`.
Development builds used `0.2.1-dev.1`; finalized at `0.2.1` after approval.

## Current behavior and scope

Auto treats C, C++, Java, and Go sources as plain text. Add all four to the
bundled languages described in
[Stage 07](../features/001_initial_mvp/07_syntax_highlighting.md). Keep the
existing worker limits, failure handling, and theme behavior.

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
  declarations and calls (including parenthesized callees such as `(add)(1, 2)`
  and `(s.run)(1)`), fields, Boolean and null constants, and upper-case
  identifiers as constants. Member calls such as `s.run()` color
  `run` as a function, and plain field accesses color the field as a property.
  C++ also colors its own keywords, `auto`, `nullptr`, `this`, raw strings,
  template function and method names, qualified function names and
  destructors, methods declared in a class, qualified member calls such as
  `w.Base::draw()`, explicit destructor calls such as `w.~Widget()`, qualified
  destructor calls such as `Base::~Base()`, and parenthesized member calls such
  as `(item.paint)()` and `(w.a::b::Base::paint)()`. Qualification depth is
  unlimited. Function pointers such as `(*hook)(1)` keep their terminal color.
  C++ also colors the operators `<=>`, `.*`, and `->*`. The casts
  `static_cast`, `dynamic_cast`, `const_cast`, `reinterpret_cast`, and
  `typeid` color as keywords, not functions. C keeps `auto` as a
  storage-class keyword. Macro bodies after `#define` are opaque preprocessor
  text in the grammar and keep their terminal color.
- A3. Java colors comments, strings, characters, escapes, numbers, keywords,
  types, class and constructor names, method declarations and invocations,
  annotations, Boolean and null literals, and upper-case constants, including
  single-letter ones such as `X`. Binary literals such as `0b1010` color as
  numbers.
- A4. Go colors comments, strings, runes, escapes, numbers, keywords,
  operators, types, function and method declarations, calls including method
  and built-in calls, fields (including keys in struct and named-type
  literals), `&^` and `&^=`, and `true`, `false`, `nil`, and `iota`. Method
  names in declarations and calls color as functions, not properties.
- A5. Plain local identifiers keep their terminal color in all four languages.
  Java has no field or operator captures apart from the annotation `@`, so
  Java fields and operators also keep their terminal color.
- A6. The grammars ship with the executable and work offline through the
  existing worker. They come from the upstream crates `tree-sitter-c` 0.24.2,
  `tree-sitter-cpp` 0.23.4, `tree-sitter-java` 0.23.5, and `tree-sitter-go`
  0.25.0, each pinned exactly like the other grammars. Document detection and
  IDs in the README.
- A7. **Language…** lists Auto and Plain Text first, then every language
  sorted by its label, ignoring case: C, C++, CSS, CSV, Go, HTML, INI, Java,
  JavaScript, JSON, Markdown, Python, reStructuredText, Rust, TOML, TSV,
  TypeScript, XML, YAML. Worker protocol codes keep registration order.
  (Requested by the user during PR review.)
- A8. Compiling each bundled query stays far below the 250 ms analysis
  budget, so a C or C++ file does not fall back to plain text on first
  analysis.

## Implementation

- Built-in queries rank captures on one node by query order, earliest first.
  Existing languages additionally let properties win ties. C, C++, Java, and Go
  opt out of that rule so method names can outrank the generic field capture.
  Their queries list specific patterns before generic ones.
- The upstream C++ query only extends the C query. ede ships its own ordered
  `c-family.scm`, shared by both grammars, plus `c.scm` and `cpp.scm` for
  tokens that exist in only one grammar. C++ compiles `cpp.scm` before
  `c-family.scm`. Java and Go use the upstream queries followed by ede's
  `java.scm` and `go.scm` additions, so upstream patterns keep precedence.
- C and C++ function names use one capture, `@function.target`, on every
  call's callee and every function declarator. `function_name` in the engine
  follows qualified identifiers, member access, parentheses, templates, and
  destructor names down to the name and colors only that identifier. It skips
  comments, which Tree-sitter lists among named children. Other shapes, such as
  function pointers, stay uncolored. Two shallow C++ captures,
  `template_function` and `template_method`, cover template names the
  resolver does not reach: references such as `&twice<int>` and dependent calls
  such as `obj.template f<int>()`. Earlier revisions used
  one query pattern per nesting shape. Against the C++ grammar each nested
  pattern cost about 10–30 ms to compile, so the C++ query took 130–155 ms
  of the 250 ms analysis budget, and highlighting tests timed out
  intermittently on a 4-core Linux container. The two broad patterns bring
  the whole C++ query to about 10–18 ms in a release-mode probe.
- The picker sorts a copy of the registrations once (`Choice::options`). Wire
  codes still come from `LANGUAGES` order.
- Each built-in query is assembled from a list of parts. The JSON and CSS
  additions move from a separate match into those lists.
- Language codes on the worker protocol are positions in the registration list.
  The new languages follow TSV, so the Markdown inline query code moves from 16
  to 20.

## Known limitations

These come mostly from the upstream grammars and queries. They are accepted
for this release.

- C: `goto` labels use the `markup` color, as Rust lifetimes do. Some compiler
  extensions such as `__extension__` and `__thread` are uncolored.
  `_Static_assert` and `typeof` color as functions, and `_Thread_local` as a
  type.
- C++: `export module` and `import` misparse and color as types.
- Java: record names, `@interface` names, and scoped annotations such as
  `@org.Foo` are uncolored.
- Go: an identifier key in a literal of a named map, slice, or array type
  colors as a property, because syntax alone cannot tell it from a struct.
  Examples are `M{k: 1}` with `type M map[string]int`, `IDs{idx: 2}` with
  `type IDs []int`, and `Arr{idx: 4}` with `type Arr [4]int`. Before this
  release those keys were uncolored. Keys in elided nested literals such as `[]Point{{X: 1}}` keep
  their terminal color.
- Go: interface method elements color as properties. Explicitly instantiated
  generic calls such as `Map[int, string](nil)` color the function as a type.

## Validation record

Environment: Linux x86_64 container (4 cores), Rust 1.100.0. Every test run
recorded here used debug builds. The query compile timings under A8 come from a
separate release-mode probe that compiles the bundled queries with the same
pinned crates. The owner ran the workspace suite on macOS arm64, and GitHub CI
runs Linux and macOS, including release-mode highlighting tests on Linux.

- A1. `tests/terminal.rs` `new_syntax_formats_are_detected_and_selectable`
  opens `lib.H`, `Lib.HPP`, `widget.Cc`, `Main.JAVA`, and `main.Go`. It checks
  the detected language in Tab Details, the keyword color on screen, and manual
  selection from **Language…**. `header_association_selects_cpp` maps `h` to
  `cpp` in `highlighting.toml`, and `widget.h` opens as C++ with `class` colored.
  `tests/highlighting.rs` `markdown_fences_use_c_family_java_and_go` covers the
  fence aliases `C`, `c++`, `java`, and `go`, plus a custom Go query. The unit
  test `language_picker_preserves_target_and_focus_through_resize` expects the
  last picker entry. That was Go in registration order and is YAML after A7.
- A2. `c_highlights_declarations_calls_fields_and_literals` and
  `cpp_highlights_classes_methods_and_qualified_names` assert each listed
  category, including member calls versus field accesses, the lower-case
  `nullptr` through the null-literal pattern, a three-scope call, and
  out-of-class destructors two and three scopes deep. The owner's PR review
  added the direct C call `add(p.xs`, parenthesized C names, qualified member
  and explicit destructor calls (with `item.Base::size` as a property control),
  all four casts and `typeid` as keywords, template function and method calls,
  and `<=>`, `.*`, and `->*`. Its re-review added parenthesized member calls
  in C and C++, three-scope member calls through `.` and `->`, and a qualified
  destructor call inside a derived class. Each has a plain-field property
  control.
- A3. `java_highlights_types_methods_annotations_and_literals` passes,
  including the constructor `Greeter()`, the single-letter constant `K` at
  its declaration and use, and `0b1010`.
- A4. `go_highlights_methods_builtins_and_literals` passes, including `Scale`
  as a function at its declaration and call, struct and named-type literal
  keys as properties with a map key as an uncolored control, and `&^`/`&^=`.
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
  destructors, a weak `NULL` assertion, and doc-comment wording. All are
  fixed above. Its re-review found only that destructors stopped at two
  scopes; a three-scope pattern and test now cover them. It recorded the
  upstream gaps listed under Known limitations.
- Owner review on PR #36 (seven findings): the new assertions failed on the
  reviewed head `69da808` and pass with the query changes. Removing the direct
  C call pattern fails `add(p.xs`; removing the C++ template-function pattern
  fails `make`; removing the Java constructor pattern fails `Greeter()`. Each
  of those mutations had survived the earlier suite. The owner's macOS arm64
  run of `69da808` passed the full workspace suite (560 passed, 17 ignored).
- `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, and
  `cargo test --workspace -- --test-threads=4` passed. Ignored stress and
  desktop-clipboard tests stayed disabled, as in the normal suite.
- A2/A8. Owner re-review of `1181091`: parenthesized qualified member calls
  (`(w.a::b::Base::paint)()`, `(p->Base::paint)()`) colored as properties.
  New assertions for `shade`, `blend`, `fill`, and `Ghost` failed (`shade`
  was a property) before the fix. While fixing it, a 15-run loop of
  `cargo test --test highlighting` failed in 10 runs with the per-shape
  patterns. The worker returned a timeout instead of ranges. At `1181091` it
  failed 1 of 12. Query compile timing (release-mode probe): C++
  130 ms at `1181091`, 155 ms with the per-shape fix, and about 10 ms with
  `@function.target`. After the change, 20 of 20 loop runs passed.
- The resolver adds a four-scope call `a::b::c::d::deep()`, a four-scope member
  call, and function-pointer controls `(*hook)(1)` and `int (*hook)(int)`.
  With `function_name` forced to return `None`, the C, C++, worker, and fence
  tests fail.
- A7. Unit test `syntax::tests::picker_lists_languages_alphabetically`
  failed on the registration order and passes sorted. The picker unit test
  now expects YAML last. Terminal tests select languages at their sorted
  positions.
- A2. Owner re-review of `40af6d4` found two regressions from the resolver.
  First, comments inside parentheses or destructor names hid the name, because
  Tree-sitter lists comments among named children. Second, dependent template
  calls (`obj.template f<int>()`, `p->template f<double>()`,
  `T::template f<int>()`) and template references (`&twice<int>`) lost
  function coloring. New assertions failed before the fix (`named)(int` and
  `invoke`). The resolver now skips extras, and the C++ query restores the
  shallow `template_function` and `template_method` captures. The C++ query
  still compiles in about 10–18 ms (release-mode probe). Mutations:
  - Not skipping extras fails `named)(int` and `daub`.
  - Removing the `template_function` capture fails `twice<int>`.
  - Removing the `template_method` capture fails `invoke`.
  A resolver branch for `dependent_name` changed no test result, so it was
  removed: the shallow captures already color those names. 15 of 15 loop runs
  passed.
- The owner's one-time macOS failure of
  `clipboard_settings_validate_save_and_reload` did not reproduce in 25
  isolated Linux runs. The owner reproduced it on the unchanged `main` base.
  It involves no syntax highlighting and is tracked separately.
- Version: the user approved finalizing. `main` was still at `0.2.0`
  (`66f2158`). The manifest and lockfile both report `0.2.1`.

Status: complete. Version finalized at `0.2.1`; awaiting merge.
