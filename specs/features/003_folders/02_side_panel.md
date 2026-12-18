# 02 — Side panel

Final stage version `0.3.0-stage2`. Base `feat/folders` with
[stage 01](01_folder_sessions.md) merged. Implementation branch
`stage/folders_side_panel` when authorized.

## Outcome

A folder session shows its folder tree in a panel on the left. Folders and
files are distinguished by colored indicators. The user browses with the mouse
or keyboard, opens files by double-click or Enter, collapses and resizes the
panel, and sets Folder Options. The panel state is restored after Quit and
relaunch. Sessions without a folder are unchanged.

## Layout

- The panel occupies the left columns of the content rectangle between the
  two workspace rules. A one-column divider separates it from the document,
  drawn with the workspace rule's thin style (`│`).
- Rows from the top of the panel:
  1. Header: the session's folder name (clipped with `…`), then **⚙**
     (Folder Options) and **‹** (collapse) right-aligned.
  2. Action row, when **Show action buttons** is on: **+File**, **+Dir**,
     **Ren**, **Del**. In this stage the buttons are drawn and focusable but
     disabled; stages 03 and 04 enable them. Clip buttons that do not fit.
  3. Tree rows for the remaining height.
- Width starts at `min(30, terminal width / 4)` columns, minimum 12. The
  document always keeps at least half the content width. When the document
  would be narrower than 20 columns, the panel is hidden for display only; its
  saved state is unchanged and it reappears when the terminal grows.
- Collapsed: the document uses the full width except a one-column strip at
  the left showing `›` on the first content row, which reopens the panel.
- The document, caret, pointer selection, drag autoscroll, Find and Find &
  Replace placement all use the content rectangle after the panel is removed.
  Overlays and dialogs keep using the whole terminal.

## Tree model

- The root is always expanded. Each folder lists its entries only when first
  expanded, and only its direct children.
- Order: folders, then files, each sorted by name ignoring case, with a byte
  comparison as tie break. Names that are not valid UTF-8 display with `�`
  replacements and keep their native bytes for every operation.
- Entries other than regular files, directories and symlinks (sockets, FIFOs,
  devices) are shown as files and cannot be opened; Enter reports
  `NAME is not a regular file.`
- An expanded folder that cannot be listed shows one dim child row with the
  error, for example `Permission denied`.
- Large folders: show the first 5,000 entries and a final dim row
  `… N more not shown`.
- Listing runs off the input thread. A folder being listed shows a dim
  `loading…` row.
- **Show hidden files** off hides names starting with `.` at every level.
- Symlink display, loop handling and refresh are in
  [stage 05](05_symlinks_and_external_changes.md). Until then, symlinks are
  shown by what they point to without a marker.

## Rendering

| Element | Style |
| --- | --- |
| Indent | Two columns per level below the root. |
| Folder indicator | `>` collapsed, `v` expanded, yellow. |
| Folder name | Cyan. |
| File indicator | `-`, magenta. |
| File name | Default foreground. |
| Selection | Reverse video across the panel width. |
| Active tab's file | Bold name, when visible. |
| Overflowing name | Clipped with `…`. |

Panel buttons use the Sessions role colors: **+File** and **+Dir** green,
**Ren** yellow, **Del** red, **⚙**, **‹** and `›` default foreground. In this
stage the action buttons are disabled and drawn dim; their role colors appear
when stages 03 and 04 enable them. Only the 16-color palette is used. Check readability in a dark and a light
terminal theme.

## Mouse

- Single click on a row selects it. A click on a folder's indicator toggles it.
- Double-click on a folder toggles it. Double-click on a file opens it in this
  session, or switches to its tab if already open. Double-click uses the
  existing row, position and 400 ms rules.
- Scroll wheel over the panel scrolls the tree, not the document.
- Drag the divider to resize, within the width limits. Release ends the drag.
  A drag is not a text selection and does not move the caret.
- **‹** collapses, the `›` strip expands, **⚙** opens Folder Options.

## Keyboard

New commands, configurable in Settings and listed in the Actions pane under
a new **Folder** category: `toggle_folder_panel` (Ctrl+B), `focus_folder_panel`
(Ctrl+E), `folder_options`, `widen_folder_panel` (Alt+Right in the panel),
`narrow_folder_panel` (Alt+Left in the panel). Outside a folder session the
commands are unavailable and report `Not a folder session.`

With the panel focused:

| Key | Action |
| --- | --- |
| Up, Down, Home, End, PageUp, PageDown | Move the selection and keep it visible. |
| Right | Expand a folder, or move to its first child if expanded. |
| Left | Collapse a folder, or move to the parent. |
| Enter | Toggle a folder, or open a file. |
| Escape, Ctrl+E | Return focus to the document. |
| Tab | Move between header buttons, action row and tree, as in other panes. |

Typing letters in the panel does not edit the document. Focusing the panel
expands it if collapsed.

## Folder Options

A small pane in the existing pane style with two checkboxes, **Show hidden
files** and **Show action buttons**, both on by default, and **Close**.
Changes apply immediately. Escape or an outside click closes it.

## State and restore

- Each window keeps its own selection, scroll offset, expanded set, width,
  collapsed flag and Folder Options while attached.
- Extend the stage 01 folder record with width, collapsed, the two options
  and expanded folders as root-relative native paths. Bound the expanded list
  so the record stays under the catalog's 64 KiB record limit; drop the
  deepest entries first when it would not fit.
- Write changes back debounced (one second) and at Quit and session switch.
  The last write wins. A window attaching to the session, and the next launch,
  start from the saved values. Expanded folders that no longer exist are
  ignored.
- Close Session discards the record (stage 01), so reopening the folder starts
  with defaults.

## Acceptance and checks

- **P1.** Layout geometry at 40×8, 80×24 and 200×50: panel width rules, the
  20-column document threshold, collapse strip, and that document rendering,
  caret, mouse selection, autoscroll and Find use the reduced rectangle.
- **P2.** Tree order, case-insensitive sort, non-UTF-8 names, special files,
  unreadable folders, the 5,000 entry cap, and hidden-file toggling.
- **P3.** Mouse: select, toggle by indicator and by double-click, open by
  double-click, existing-tab focus, wheel scrolling, divider drag limits and
  that a drag leaves the caret and selection alone.
- **P4.** Keyboard: every key in the table, focus moves, the Actions pane
  entries, rebinding, and unavailable commands outside a folder session.
- **P5.** State: two windows on one folder session keep independent panel
  state. Quit and relaunch restores width, collapsed, options and expanded
  folders. Close and reopen starts fresh. The expanded-list bound holds for a
  deep tree.
- **Live (pending).** Colors in a dark and a light theme, divider drag, wheel
  and double-click delivery in macOS Terminal and Ubuntu Ptyxis.

## Implementation notes and amendments

- **Catalog.** The folder session record (kind 4) moves to layout `2`: the
  root, then width (0 = default), collapsed, Show hidden files, Show action
  buttons and the expanded folders as root-relative native paths. Layout `1`
  (stage 01) still reads, with default panel state. `FolderPanel::bound`
  drops invalid and duplicate paths and then the deepest ones until the
  expanded paths fit 48 KiB, so the record stays under the 64 KiB limit. A
  new `Change::FolderPanel { id, panel }` replaces the state; a save for a
  session that no longer exists is ignored.
- **Where state lives.** Each window's `AppState.folder` holds a `Panel` for
  the attached folder session, built from `SessionRow.panel` when the window
  attaches. Listing runs on one worker thread per panel
  (`app::folder::tree::Lister`); results are applied on the input thread.
  Saves go through `Action::SaveFolderPanel` one second after the last
  change, when the window leaves the session, and before `FinishQuit`.
- **Restored folders.** An expanded folder that is no longer a folder in its
  parent's listing (or fails as not found) is dropped silently, with its
  restored descendants, and the smaller set is saved.
- **Hidden for display.** With ede's 40-column minimum, the half-width rule
  always leaves the document at least 20 columns, so the 20-column threshold
  is reachable only below 40 columns. It is implemented and unit tested in
  `app::folder::geometry`.
- **Find.** The Find window and its minimized bar stay inside the document
  columns. When those are fewer than the 40 the Find controls need (a 40- to
  about 50-column terminal with the panel open), the window extends over the
  panel rather than breaking its layout.
- **Selection.** The selected row is reverse video; it is also dim while the
  panel does not have focus. The action row's buttons are drawn dim and are
  focusable but do nothing; **Del** is clipped at the default width of a
  80-column terminal (20 columns).
- **Keys.** The new `folder` shortcut context holds movement, Enter, Escape,
  Tab/F6 and `widen_folder_panel` / `narrow_folder_panel`.
  `toggle_folder_panel` (Ctrl+B), `focus_folder_panel` (Ctrl+E) and
  `folder_options` are global. The new defaults step aside when a
  configuration already assigns the same chord (for example `quit = ['Ctrl+B']`),
  so older configurations stay valid. Global commands keep working while the
  panel has focus. Space activates the focused panel control.
- **Pointer.** Rows act on press: a press on a folder's indicator toggles it;
  two presses on the same row within the double-click interval toggle a
  folder or open a file. The header buttons and the `›` strip act on release
  like other buttons.
  A press that started outside the panel (a document selection drag) ends
  through the ordinary handlers wherever it is released. While a save or
  quit confirmation is pending, presses on the tree do nothing. The wheel
  over the part of Find that covers the panel scrolls Find.
- **Saving.** A save the busy editor queue refuses stays pending and is tried
  again. At Quit the panel save is submitted only when Quit still fits in
  the queue after it, so the save never displaces Quit. Tree rows arriving
  or scrolling are treated as background layout changes, so they do not
  cancel a press on an unmoved control.

## Validation record

Linux x86_64 container, Rust 1.100.0, version `0.3.0-stage2.dev.1`; the
finalized build reports `ede 0.3.0-stage2`. A separate review agent read the
diff against `REVIEW.md`; its findings (drag release over the panel, panel
opens during a pending guard, Quit queue room, wheel over Find, retry of a
refused save, background tree changes cancelling presses) were fixed and
covered by `panel_respects_outside_drags_guards_and_find`.

| Check | Evidence | Result |
| --- | --- | --- |
| P1 | `app::folder::tests::layout_reserves_the_panel_columns_at_each_size` (40×8, 80×24, 200×50: widths, divider, header, Content target, Find inside the document, welcome actions, collapse strip, ordinary sessions unchanged), `pointer_presses_in_the_panel_never_move_the_caret`, `width_rules_follow_the_terminal` (default, minimum, half-width and 20-column rules) | Pass |
| P2 | `app::folder::tree::tests::*` (order, case, byte tie break, non-UTF-8 names, special files, unreadable folders, 5,000 cap, hidden names, loading and error rows, restored folders), `app::folder::tests::tree_order_and_folder_options` | Pass |
| P3 | `app::folder::tests::mouse_selects_toggles_opens_scrolls_and_resizes` (select, indicator toggle, double-click toggle and open, wheel, divider drag limits with no intent or capture, header buttons and strip), `panel_respects_outside_drags_guards_and_find` (document drag released over the panel, pending guard, wheel over Find at 44 columns, refused save retried) | Pass |
| P4 | `keyboard_moves_expands_opens_and_returns_focus` (every key, Tab order, Escape, Ctrl+E, Ctrl+B, Alt+Left/Right, global commands in the panel), `folder_commands_are_rebindable_listed_and_refused_outside_folder_sessions` (Actions **Folder** category, rebinding, `Not a folder session.`), `settings::keys::tests::folder_defaults_yield_to_existing_shortcuts`, README catalog test | Pass |
| P5 | `state_restores_saves_debounced_and_is_per_window` (restore, dropped folders, one-second debounce, session switch, Quit, two windows), `editor::shared::tests::folder_panels_save_restore_and_start_fresh_after_close` (later attachment and launch, last write wins), `editor::shared::closing::tests::closing_a_folder_session_discards_its_panel_state`, codec tests `folder_panels_round_trip_and_layout_1_records_still_decode`, `expanded_folders_are_bounded_deepest_first`, `invalid_folder_sessions_are_rejected` | Pass |
| PTY | `tests/terminal.rs::folder_panel_opens_files_and_restores_after_relaunch` (keyboard open, Alt+Right, Quit, relaunch restores expanded folder and tab) | Pass |
| Mutation | Disabling the expanded-list bound in `FolderPanel::bound` fails `expanded_folders_are_bounded_deepest_first` ("Session record exceeds storage limit") | Fails as intended |
| Regression | `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256` | Pass |

Pending live checks (macOS Terminal and Ubuntu Ptyxis in UTM): colors in a
dark and a light theme, `⚙` drawn one cell wide, divider drag, wheel and
double-click delivery. Planned for
[stage 07](07_integrated_live_acceptance.md) unless run earlier.

### Handoff to stage 03

- Panel state: `app::folder::Panel` (one per window, on `AppState.folder`),
  built from `SessionRow.panel`; tree model and listing in
  `app/folder/tree.rs` (`Tree`, `Lister`, `RowKind`). Call `Panel::touch`
  after any change that should be saved.
- After creating or renaming an entry, re-list its parent: remove the
  parent's listing from `Tree` (add a small `Tree::invalidate(folder)`
  that drops the listing and rebuilds) and call `Panel::request_wanted`;
  then select the new row by path with `Panel::select` and
  `Tree::index_of`.
- Layout and drawing: `ui/folder.rs` (`place`, `add_folder_targets`,
  `render`). The action row buttons are `Control::FolderAction(0..=3)`,
  drawn dim and ignored in `AppState::folder_command`; enable 0–2 there and
  give them role colors in `render`. An inline name field can reuse the
  tree row rectangle from `FolderLayout::tree`.
- Right-click: `src/app.rs::pointer` passes events to
  `AppState::folder_pointer` first while no modal is open; handle
  `MouseEventKind::Down(MouseButton::Right)` there. Shift+F10, F2 and Delete
  belong in the `folder` shortcut context (`settings/keys.rs`, next to
  `widen_folder_panel`), and the README keymap table must be regenerated
  (the `documented_default_catalog_matches_dispatch` test prints it).
- Catalog: the folder record is layout 2 (`codec.rs`, `FOLDER_LAYOUT`);
  `Change::FolderPanel` replaces the panel state.
- Test outside this feature to watch: `clipboard_settings_validate_save_and_reload`,
  the guard for the Settings click race fixed in 0.2.2
  ([#37](https://github.com/rapidclock/ede/issues/37), closed). (Corrected
  in stage 07: this note first cited #38, an unrelated offscreen-copy flake.)
