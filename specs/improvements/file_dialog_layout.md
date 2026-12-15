# Improvement Spec — File dialog layout and colored path

**Status** — Approved design (decisions below confirmed by the user
2026-12-15); implemented and independently reviewed on
`enhance/file-dialog-layout`, PR
[#45](https://github.com/rapidclock/ede/pull/45). Not merged.
**Release** — Target `0.2.8`, a patch from `0.2.7` on `main` (confirmed by the
user). Development used `0.2.8-dev.1`; the user asked for the version to be
finalized at `0.2.8` after review, and both CI jobs run on that final commit.
**Branch** — `enhance/file-dialog-layout`, based on `main` at `82f26f4`
(0.2.7).

Applies to every dialog built on the shared file picker: Open File, Follow
File, Save As (all routes, including remote Save As), and Export Retained Copy.
This supersedes the picker layout and red-component coloring described in
[file_picker_path.md](file_picker_path.md#completion-and-feedback), including
its requirement to expose the completion key in the picker. Path parsing,
preview, completion, submission, and worker revocation are unchanged.

## Current behavior (0.2.7)

```text
┌ Open file ─────────────────────────────┐
│Dir /Users/rt/Developer/rust/ede        │  status row: Dir, Loading, notes, errors
│> .git/                                 │
│  src/                                  │
│Path [Tab] /Users/rt/Developer/rust/ede/│
│[Up] [Prev] [Next] [Open] [Cancel]      │  left-packed buttons
└────────────────────────────────────────┘
```

- The top row shows `Dir <directory>` (or `Loading <directory>`), replaced by
  an error in red text, the native-path note, the Export note, or the guarded
  Save label.
- The path label is `Path [Tab]` when Tab completes, else `Path`.
- The field is uncolored except the first invalid component, which is red.
- Buttons sit at fixed offsets from the left: Up, Prev, Next, Open, Cancel.
- Clicking in the field only places the caret.

## Requested outcome

```text
┌ Open file ─────────────────────────────┐
│                                        │  message row (blank when no message)
│> .git/                                 │
│  src/                                  │
│‹ Prev ──────────────────────── Next ›  │  separator; paging only when needed
│Path /Users/rt/Developer/rust/ede/      │  colored, clickable segments
│[Up]                     [Open] [Cancel]│
└────────────────────────────────────────┘
```

### 1. Message row replaces the `Dir` row

- The `Dir <directory>` text is removed; the Path field already shows the
  directory.
- The top inner row stays reserved for messages so the list never shifts.
  It is blank when there is nothing to say.
- Errors (any picker field message: invalid path, busy path, empty submit,
  no matching names, worker failures) fill the whole row with a red
  background and light-yellow text, fitted to the row width.
- Notes are plain dim text: the native-path note, the Export note, the guarded
  Save label, and `Loading…` while a request is pending. Priority, highest
  first: error, native-path note, Export note, guarded Save label, Loading.

### 2. Path label and field coloring

- The label is always `Path` (the `[Tab]` hint is removed). Tab completion
  keeps working, controlled by the existing keymap.
- Every `/` in the field is yellow.
- Each component (text between separators, plus a leading `~`) is colored by
  what it names, once the latest check finishes:
  - an existing, readable directory — cyan;
  - in Open and Follow, an existing regular file as the final component —
    green;
  - an invalid component — red. This covers a missing directory, a file used
    as a directory, an unreadable directory, an unsupported or broken entry,
    a final name with no possible match in Open and Follow, and an existing
    entry as the final name in Save As and Export. Every component after the
    first invalid one is red too.
  - uncolored — a final name in Open and Follow that is not an exact entry but
    still has at least one usable completion (a partial name), and a new
    final name under an existing parent in Save As and Export.
- Paths the picker supplies (start directory, entered directory, list row
  mirroring) are colored at once from the listing: directories cyan; a file
  row green in Open and Follow and red in Save As and Export, where it is an
  occupied destination.
- Editing drops the coloring of the component being edited and everything
  after it until the new check finishes; components wholly before the edit
  keep their colors. A native-only representation (a path that is not
  editable UTF-8) is uncolored apart from its separators.
- Selection highlight and caret behavior are unchanged.

### 3. Clickable directory segments

- A left click (press and release on the field) on a cyan component navigates
  to that directory: the picker lists it, makes it the relative base, and
  resets the field to that directory followed by `/`, exactly like entering a
  directory with Enter. Text after that component is dropped.
- A click on the leading root `/` of an absolute path navigates to `/`.
- Clicks anywhere else in the field (other separators, green, red, or
  uncolored text, past the end) only place the caret, as today.
- Focus stays in the Path field. A click while a paste is still being applied
  only places the caret. Navigation uses the same revocable worker request
  as Enter, so stale replies cannot apply.

### 4. Separator and paging

- A horizontal rule (`─`) spans the row between the list and the Path row.
- When the listing has an earlier page, `‹ Prev` is drawn at the rule's left
  end; when it has a later page, `Next ›` at its right end. They are the
  existing Prev and Next controls: clickable, keyboard-focusable (shown
  reversed when focused), and reachable through the existing paging keys.
- The separator costs one list row. When the box is too short to keep one
  list row with the separator (the box at a 40×8 terminal is 6 rows tall),
  the rule is omitted and paging appears as compact `[‹]` and `[›]` buttons
  in the bottom-right group, before Open.

### 5. Buttons

- `[Up]` stays at the bottom left (shown only when a parent exists).
- The primary button (`[Open]`, `[Follow]`, `[Save]`, or `[Export]`) and
  `[Cancel]` are right-aligned on the bottom row, using the shared dialog
  button layout.
- Keyboard focus order follows the visual order: list, Prev, Next, Path, Up,
  primary, Cancel (Prev and Next only when shown).

## Out of scope

- Path resolution, preview, completion, and submission rules.
- Theme-configurable colors.
- The Open Remote File dialog.

## Acceptance criteria

| ID | Observable check |
| --- | --- |
| A1 | Open the picker: no `Dir ` text; the top row is blank; the label reads `Path` with no `[Tab]`; a rule separates the list from Path; Open and Cancel end at the right edge and Up starts at the left edge. |
| A2 | Errors fill the top row with a red background and light-yellow text; the Export note and the native-path note render as plain dim text there. |
| A3 | Field colors: separators yellow, existing directories cyan, an existing file green in Open, a missing directory and everything after it red, an unmatched final name red, a partial name with matches uncolored, a new Save As name uncolored, an existing Save As name red. Mirroring a row colors immediately. |
| A4 | Editing keeps colors of components before the edit and drops the rest until the check finishes. |
| A5 | Clicking a cyan segment lists that directory and resets the field to it with `/`; clicking the root `/` goes to `/`; clicking a file or red segment only moves the caret. |
| A6 | In a directory with more than 128 entries, `Next ›` appears on the rule and pages forward; `‹ Prev` appears and pages back; both are focusable and activate with Enter. |
| A7 | At 40×8 the box keeps one list row, omits the rule, shows `[‹]`/`[›]` beside Open/Cancel when paging applies, and every control stays reachable by keyboard and mouse. |
| A8 | Existing picker behavior (preview, completion, submission, revocation, Save As/Export flows) passes its current tests, updated only for the new layout. |

## Validation record

- Test-first baseline — The new picker unit tests (`paints_components_by_what_they_name`,
  `inspection_names_the_final_component`, `resolves_a_draft_prefix_to_its_directory`,
  `supplied_paths_are_painted_and_edits_keep_earlier_segments`,
  `segment_target_browses_only_directory_components`) failed against stubs, and the
  six UI tests (`picker_layout_has_message_row_rule_and_right_aligned_buttons`,
  `picker_messages_style_errors_and_notes`, `picker_path_colors_components`,
  `picker_segment_click_browses_that_directory`, `picker_paging_sits_on_the_rule`,
  `picker_minimum_size_keeps_a_list_row_and_compact_paging`) failed against the
  0.2.7 layout, each on its own assertion.
- A1 — `picker_layout_has_message_row_rule_and_right_aligned_buttons` (80×24).
- A2 — `picker_messages_style_errors_and_notes`: error bar red/light-yellow at both
  ends of the row; Export note dim.
- A3 — `paints_components_by_what_they_name`, `inspection_names_the_final_component`,
  `picker_path_colors_components`; PTY `picker_path_segment_click_browses_that_directory`
  checks cyan and yellow cells in a real terminal; existing PTY
  `follow_picker_corrects_a_component_and_submits_the_original_draft` still sees the
  red component.
- A4 — `supplied_paths_are_painted_and_edits_keep_earlier_segments`.
- A5 — `segment_target_browses_only_directory_components`,
  `resolves_a_draft_prefix_to_its_directory`, `picker_segment_click_browses_that_directory`
  (UI), and the PTY test above, which browses by click and opens a file from the new
  listing.
- A6 — `picker_paging_sits_on_the_rule` (links, hit targets, focus order, reversed
  focus); `picker_smallest_ruled_size_keeps_one_list_row` (40×9).
- A7 — `picker_minimum_size_keeps_a_list_row_and_compact_paging` (Open and Follow);
  PTY `picker_retains_draft_through_resize_and_supports_controls_at_minimum_size`
  now pages with `[›]`.
- A8 — All existing picker unit, app, and PTY tests pass; PTY expectations changed only
  for the `Path` label and the compact paging button.
- Independent review — A separate reviewer following REVIEW.md found: (1) the primary
  button acted on list row 0 after a segment click from a list selection; (2) Tab with
  the caret before the root marked unchecked components cyan; (3) misplaced doc
  comments; (4) this record not updated; (5) the start directory colored before it was
  read; (6) no 40×9 test. All fixed: the segment click sets the field as the target
  (regression in `picker_segment_click_browses_that_directory`), completion before the
  root runs a full preview check (regression in `inspection_names_the_final_component`),
  `Dialog::new` starts uncolored (regression in
  `supplied_paths_are_painted_and_edits_keep_earlier_segments`), docs moved and added,
  and `picker_smallest_ruled_size_keeps_one_list_row` added. The three regressions
  failed before their fixes.
- Local macOS 27.2.1 ARM64 — `cargo fmt --all -- --check`, strict all-targets Clippy, and
  `cargo test --workspace --locked` passed: lib 470 passed / 3 ignored, terminal 131
  passed / 13 ignored, other binaries all passed.
- Version finalization — Manifest and lockfile both read `0.2.8`; the binary reports
  `ede 0.2.8`. `main` still reads `0.2.7`.
- CI — Draft PR (macOS job): passed on `fee1fb3` and on `98f3319` after a rerun (the
  first attempts at `8a15768` and `98f3319` were cancelled before any step ran, while
  waiting for a runner). Ready PR on the final commit: see the PR checks.
- Limitations — Not run on the Ubuntu guest locally; Linux coverage comes from CI.
