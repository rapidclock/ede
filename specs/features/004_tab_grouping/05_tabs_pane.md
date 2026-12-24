# 05 — Tabs pane

Stage version `0.4.0-dev.5`. Base `feat/tab-grouping` with stages 01–04
merged. Implementation branch `stage/tabs_pane` when authorized.

## Outcome

The Tabs pane is rebuilt so that it is always clear what a button will act
on. A **Multi Select** switch chooses between one highlighted row and checked
rows; the two never mix. Pinned tabs and groups are shown as trees above the
ungrouped tabs. The pane gains Pin, Unpin, Add to Group, Ungroup, Rename
Group, Ungroup All, Close Group, Unpin All and Close Pinned, keeps Details,
switching, Move to Session and Close with their existing flows, and grows with
its list up to the window's height.

What goes away: the `>` marker, the **Switch** button, and checkboxes while
Multi Select is off.

## Frame

- Width as today: the window's width, at most 76, less 4.
- Height: what the whole list needs, blank rows included, but at least 20 rows
  and at most the window's height less 2. In a window too small for 20 rows it
  is the window's height less 2. A pane narrower than 47 cells, where the
  bottom buttons can wrap, always has room for a second row of them. So only
  the session's tabs and the window's size change the height. Highlighting a
  row, checking a box and the Multi Select switch do not, and nothing moves
  under the pointer between two clicks.
- Inside, top to bottom: the top button row, a blank row, the list, a blank
  row, the bottom button row. When the pane, borders included, is under 12
  rows, both blank rows are dropped.
- The top row ends, right-aligned and dim, with the session's tab count
  (`13 tabs`, `1 tab`); it is dropped when fewer than two blank cells would
  separate it from the row's buttons.
- Title: `Tabs — Enter or double-click switches` with Multi Select off, `Tabs
  — Space or click checks a tab` with it on, and `Tabs` when that does not
  fit.
- The bottom border names the target ([below](#target-line)).

## List

Rows in display order:

```text
 ▪ Pinned · 2 tabs
   ├─ main.rs · active
   └─ lib.rs

  Docs  · 2 tabs
   ├─ README.md
   └─ notes.txt

  Build  · 3 tabs · collapsed
   ├─ Cargo.toml
   ├─ build.rs
   └─ ci.yml

 app.rs
 ui.rs
```

- **Pinned row**, only when tabs are pinned: `▪ Pinned` bold in blue 32, then
  dim `· N tabs` (`· 1 tab`).
- **Group row**: the chip (a space, the name, a space, bold black on the
  group's color), then dim `· N tabs`, and dim `· collapsed` when the group
  is collapsed in this window. The row has no arrow and does not collapse or
  expand anything.
- **Tab rows** under a Pinned or group row are indented with `├─`, and `└─`
  on the last; the glyphs take the group's color, and the default color under
  Pinned. A group's tabs are always listed, collapsed or not. Ungrouped tab
  rows have no glyph.
- A tab row shows the tab's markers and name as the pane does today, without
  the `>` column. The active tab is followed by dim `· active`. Long rows are
  cut with `…` before the tags.
- One blank row follows the Pinned section and each group. Blank rows scroll
  with the list, cannot be highlighted, and are skipped by the keyboard.
- The list scrolls as today and keeps the current row in view. The wheel
  moves the current row three rows, as today.
- A session with no tabs shows the pane with the top row, an empty list,
  `[Back]` alone and `No tabs` in the bottom border.
- The pane follows the session while open: rows appear, move and disappear as
  tabs and groups change here or in another window. The current row and the
  checks follow their tab or group by identity; when the current row's
  subject is gone, the nearest row becomes current.

## Multi Select off

The default whenever the pane opens.

```text
┌ Tabs — Enter or double-click switches ───────────────────────────────┐
│[Multi Select: Off]                                             6 tabs│
│                                                                      │
│ ▪ Pinned · 2 tabs                                                    │
│   ├─ main.rs · active                                                │
│   └─ lib.rs                                                          │
│                                                                      │
│  Docs  · 2 tabs                                                      │
│   ├─ README.md                                                       │
│   └─ notes.txt                                                       │
│                                                                      │
│ app.rs                                                               │
│ ui.rs                                                                │
│                                                                      │
│[Back]        [Details] [Pin] [Add to Group] [Move to Session] [Close]│
└ Selected: app.rs ────────────────────────────────────────────────────┘
```

- One row is highlighted with today's list highlight bar (bold black on
  cyan). It is the only target. There are no checkboxes.
- The pane opens with the active tab's row highlighted, or the first row
  when no tab is shown.
- Up, Down, Page Up, Page Down, Home and End move the highlight over tab,
  group and Pinned rows. A click highlights a row.
- Enter or a double-click on a tab row switches to that tab and closes the
  pane (expanding its group if collapsed). On a group or Pinned row they do
  nothing.
- Space on a tab row turns Multi Select on and checks that tab; on a group or
  Pinned row it turns it on and checks all of that row's tabs.
- The top row holds only `[Multi Select: Off]`.

Bottom buttons, after `[Back]`, by highlighted row. A button that does not
apply is absent, never dim.

| Highlighted row | Buttons |
| --- | --- |
| Ungrouped tab | `[Details] [Pin] [Add to Group] [Move to Session] [Close]` |
| Grouped tab | `[Details] [Add to Group] [Ungroup] [Close]` |
| Pinned tab | `[Details] [Unpin] [Close]` |
| Private comparison tab | `[Details] [Close]` |
| Group row | `[Rename Group] [Ungroup All] [Close Group]` (stage 06 adds `[Move to Session]` before `[Close Group]`) |
| Pinned row | `[Unpin All] [Close Pinned]` |

Without an attached session, Pin, Add to Group and Move to Session are
absent.

- `select_row` does what Enter does on the current row. `close_selected_tab`
  closes the highlighted tab; on a group or Pinned row it does nothing.

- **Details** opens Tab Details for the highlighted tab, as today; Back
  returns to the pane with the same row highlighted.
- **Pin**, **Unpin**, **Ungroup** change the tab's placement. The highlight
  stays on the tab at its new position and the list scrolls to it.
- **Add to Group** opens the
  [group chooser](03_group_chooser_and_commands.md#group-chooser) for the
  tab and returns to the pane.
- **Move to Session** and **Close** run today's flows for the one tab. As
  today, a completed close or move leaves the pane and returns to the
  editor; a cancelled or failed close, and a cancelled move, return to the
  pane with the row still highlighted.
- **Rename Group** opens the [rename dialog](#rename-group).
- **Ungroup All** and **Unpin All** dissolve the section in one transaction
  ([stage 02](02_placement_model.md#transactions)): every tab the session
  has in it becomes ungrouped, first among the ungrouped tabs in their
  order. The pane stays open and the highlight moves to the first of them.
- **Close Group** and **Close Pinned** close the tabs the section has when
  the button is pressed, through the batch close, in order, with the normal
  prompts and progress. A completed batch returns to the editor. Cancel or a
  failed save stops there and returns to the pane with the section's row
  highlighted; the group remains with the tabs that are left. A tab another
  window adds to the group during the batch is not closed, and keeps the
  group alive.

## Multi Select on

```text
┌ Tabs — Space or click checks a tab ──────────────────────────────────┐
│[Multi Select: On] [Select All] [Clear Selection]               6 tabs│
│                                                                      │
│[ ]  ▪ Pinned · 2 tabs                                                │
│[ ]    ├─ main.rs · active                                            │
│[ ]    └─ lib.rs                                                      │
│                                                                      │
│[-]   Docs  · 2 tabs                                                  │
│[x]    ├─ README.md                                                   │
│[ ]    └─ notes.txt                                                   │
│                                                                      │
│[x]  app.rs                                                           │
│[ ]  ui.rs                                                            │
│                                                                      │
│[Back]                      [Add to Group] [Move to Session] [Close 2]│
└ Selected: 2 tabs ────────────────────────────────────────────────────┘
```

- `[Multi Select: On]` is green. `[Select All]` appears beside it, and
  `[Clear Selection]` while at least one tab is checked. Both cover rows
  outside the visible part of the list.
- Every tab, group and Pinned row starts with a checkbox. There is no
  highlight bar. The keyboard's row is shown by its checkbox in bold reverse
  video; the navigation keys move it as they move the highlight.
- Space, Enter or a click anywhere on a tab row toggles its box. Nothing
  switches tabs in this mode.
- A group or Pinned row's box shows `[x]` when all its tabs are checked,
  `[-]` when some are, `[ ]` when none are. Toggling it checks all of them
  unless all are checked already, in which case it unchecks them.
- Only checked tabs are targets. With nothing checked the bottom row is
  `[Back]` alone.
- Turning Multi Select off clears every check; the keyboard's row becomes
  the highlighted row.

Bottom buttons with at least one tab checked, in this order, each present
only when it applies:

| Button | Present when |
| --- | --- |
| `[Pin]` | Every checked tab is ungrouped and has a shared row. |
| `[Unpin]` | Every checked tab is pinned. |
| `[Add to Group]` | No checked tab is pinned and every one has a shared row. |
| `[Ungroup]` | Every checked tab is in a group. |
| `[Move to Session]` | The window has an attached session and at least one checked tab is ungrouped with a shared row. |
| `[Close N]` | Always; `N` is the number of checked tabs (`[Close 1]` for one). |

- **Move to Session** with a pinned or grouped tab among the checked ones
  does not open the session list; the status row says `Unpin or ungroup N
  tabs to move` (`1 tab` for one). Otherwise it is today's move of the checked tabs.
- **Add to Group** opens the chooser for the checked tabs.
- **Close N** is today's batch close of the checked tabs.
- After Pin, Unpin, Add to Group or Ungroup the pane stays open and the
  boxes stay checked.
- As today, a completed Close N or move returns to the editor. A cancelled
  or failed close, and a cancelled move, return to the pane with Multi
  Select on and the remaining tabs still checked.
- `select_row` toggles the current row's box. `close_selected_tab` runs
  Close N, and does nothing with no tab checked.
- The pane always opens with Multi Select off, except on those returns.

## Target line

The bottom border always says what the buttons act on:

| State | Text |
| --- | --- |
| Off, tab row | `Selected: NAME` |
| Off, group row | `Selected: group NAME · N tabs` |
| Off, Pinned row | `Selected: Pinned · N tabs` |
| On, some checked | `Selected: N tabs` (`Selected: 1 tab`) |
| On, none checked | `Nothing selected` |
| No tabs | `No tabs` |

Long names are cut with `…`. When the pane is too narrow for the text, the
border shows as much as fits.

## Rename group

```text
┌ Rename group ────────────────────────────────┐
│                                              │
│ Name [Documentation________________]         │
│                                              │
│[Cancel]                                [OK]  │
│                                              │
└──────────────────────────────────────────────┘
```

Opens with the current name selected. Enter or **OK** renames; Escape,
**Cancel** or a click outside returns to the opener unchanged. A name equal
to the current one after trimming closes without a change; a change of
letter case only is a rename. Validation messages from
[stage 02](02_placement_model.md#group-names) appear in red under the field
and keep the dialog open. On `Group was renamed in another window.` the
dialog stays open, shows the message under the field and reloads the current
name. If the group was deleted meanwhile, the dialog closes with `That group
no longer exists.` The dialog takes the place to
return to, so stage 07 can open it from the strip.

## Narrow and short windows

- When a button row does not fit, it uses short labels: `Multi: Off` /
  `Multi: On`, `All`, `Clear`, `Group` (Add to Group), `Move`, `Rename`,
  `Ungroup` (also for Ungroup All), `Unpin` (also for Unpin All), `Close`
  (also for Close Group and Close Pinned; `Close N` keeps its count). If the
  short labels still do not fit, the row wraps as dialog buttons do today.
- The list keeps at least one row. Blank rows inside the list are dropped
  when the list has fewer than six rows.

```text
┌ Tabs ────────────────────────────┐
│[Multi: On] [All] [Clear]   6 tabs│
│[x]    ├─ README.md               │
│[x]    └─ notes.txt               │
│[Back] [Group] [Ungroup] [Close 2]│
└ Selected: 2 tabs ────────────────┘
```

## Focus and keys

Focus order: Multi Select, Select All, Clear Selection, the list, Back, then
the action buttons left to right. The list has focus when the pane opens.
Escape and **Back** close the pane. Tab, Shift+Tab, F6 and Enter on a button
work as in other dialogs.

## Status messages

`Pinned NAME` / `Pinned N tabs`, `Unpinned …`, `Removed NAME from GROUP` /
`Ungrouped N tabs`, `Ungrouped GROUP`, `Renamed GROUP to NAME`. Refusals from
the registry ([stage 02](02_placement_model.md#transactions)) go to the
status row and leave the pane as it was.

## Acceptance and checks

| Check | Criterion |
| --- | --- |
| C1 | Frame: as high as the list needs, at least 20 rows and at most the window's height less 2, at 24, 40 and 60 rows and in windows too small for 20 rows; every row in view when there is room; the same height whatever is highlighted or checked, also where the buttons wrap; width unchanged; blank rows dropped under 12 rows; titles and their fallback; the tab count in the top row and its omission when the row is full; the pane for a session with no tabs. |
| C2 | List fixtures: no pins or groups (plain rows, no glyphs, no `>`), pins only, groups only, both, a collapsed group, 150 tabs with ten groups. Tree glyph colors, chip colors, `· N tabs`, `· collapsed`, `· active`, blank rows and clipping match the rules. |
| C3 | Off: exactly one highlighted row; no checkbox is drawn; navigation keys cover every row type and skip blanks; click highlights. |
| C4 | Off: Enter and double-click switch on a tab row and do nothing on group and Pinned rows; switching to a tab in a collapsed group expands it. |
| C5 | Off: the button row for each row type in the table, including a private comparison tab and a window without a session; absent buttons leave no gap and no focus stop. |
| C6 | Off: Details, Pin, Unpin, Ungroup, Add to Group, Move to Session and Close act on the highlighted tab only, whatever was checked before Multi Select was turned off. Placement actions keep the pane open; a completed Close or Move returns to the editor; a cancelled one returns to the pane. |
| C7 | Group and Pinned rows: Rename Group, Ungroup All, Close Group, Unpin All, Close Pinned; a cancelled Close Group returns to the pane and keeps the group with its remaining tabs; a completed one returns to the editor. Ungroup All includes a tab a peer added that this window has not seen; Close Group does not close a tab added after it began. |
| C8 | On: no highlight bar; reverse-video box follows the keys; Space, Enter and click toggle; nothing switches tabs; double-click toggles twice. |
| C9 | On: group and Pinned boxes show all, some, none and toggle their tabs; Select All and Clear Selection cover off-screen rows. |
| C10 | On: each button's presence rule, one test per row of the table, including the mixed selection where Move stays and refuses with the count, and the all-pinned selection where Move is absent. |
| C11 | On: actions apply to checked tabs only and never to the keyboard's row when it is unchecked. Boxes stay after placement changes. |
| C12 | Switch transitions: Space while off turns on and checks the row; turning off clears checks; a cancelled or failed Close N returns to the pane on, with the remaining tabs checked; a completed one returns to the editor, and the pane next opens off with nothing checked. |
| C13 | The target line for every state in its table. |
| C14 | Rename dialog: selection on open, every validation message, same-name no-op, case-only rename, group deleted meanwhile. |
| C15 | Following the session: a peer pins, groups, renames and closes tabs while the pane is open in both modes; rows, the current row and the checks update as specified. |
| C16 | Short labels and wrapping at 60, 44 and 36 columns; the small mockup above at 40×8. |
| C17 | Existing behavior kept: Tab Details content, the Move to Session flow with its cancel back to the pane, batch close prompts and progress, Select All over hidden rows, the wheel step, and `select_row` and `close_selected_tab` in both modes and on group rows. |
| C18 | PTY: open the pane, pin a tab with the button, turn Multi Select on, check two tabs, add them to a new group, rename the group from its row, close the group. |
| Regression | `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`. |

Mutation checks: let Close with Multi Select off use leftover checks and
confirm C6 fails; let Close N include the keyboard's unchecked row and
confirm C11 fails; let Move to Session accept a mixed selection and confirm
C10 fails.

Live checks pending for stage 08: the pane at its least and at its full height
in macOS Terminal and Ubuntu Ptyxis; reverse-video checkbox visibility on dark and light
themes; double-click timing.

## Implementation notes and amendments

### Pane

- **Height.** Until `0.4.0-dev.10` the pane always had the window's full height.
  The user changed that after using it ([decision 36](overview.md#decisions)).
- **Scrolling.** The list scrolls only as far as it must to show the current
  row, so a click in a scrolled list leaves the rows in place.
- **Double-clicks.** In a small pane the first click can wrap the buttons, or
  shorten their labels, and so put something else under the pointer. The second
  click still counts for the row that the first one was on. After a click on a
  button it does nothing to another one that is there by then.
- **Nearest row.** When the current row is gone and one row on each side is as
  near, the later one becomes current. After Ungroup All and Unpin All that is
  the first of the freed tabs.
- **Keys from a button.** Space acts on the current row, and the navigation
  keys move it, wherever the focus is; the list then has the focus. Enter is
  the key that presses a focused button. `close_selected_tab` works from any
  button too.
- **Focus of a button that goes away.** It moves to the list, and from Clear
  Selection to Select All.
- **Title.** It names the key bound to Enter's action, and is
  `Tabs — double-click switches` when there is none.
- **Tab rows.** One blank comes before the markers and the name, which are the
  same text as in the tab strip: `   └─ *! a · active`.
- **Comparison tabs in a selection.** They count as ungrouped tabs without a
  shared row. A selection with one of them and a tab that can move offers Move
  to Session, and the session list then says `Cannot move a private
  comparison`, as before.

### Closing

- **Close Group and Close Pinned** also skip a tab that another window takes out
  of the section during the batch, as Close Tabs to the Left and Right do.
- **A close that stops** highlights the tab it stopped at or, with Multi Select
  on, puts the keyboard there. For a section it highlights the section's row. So
  does one that ends without the tabs that another window keeps, with the first
  of them (stage 08).

### Placement and renaming

- **Reports.** Pin, Unpin, Ungroup, Ungroup All and Unpin All are reported in
  the status row. So is a failure, also when the editor is too busy to take the
  change, and the pane stays as it was. Until the change is on the screen,
  pressing these buttons again does nothing.
- **Unpin All.** `Unpinned N tabs` counts the tabs that this window showed as
  pinned. All pinned tabs of the session are unpinned.
- **Rename while the editor is busy.** The dialog stays open and says so under
  the field. A request that cannot be queued is answered like a refused one.

### For later stages

- `app::tabs` holds the pane's state and `ui::tabs` its geometry and drawing.
  `Pane::actions` decides which buttons there are and `press_tabs_button` runs
  them. Stage 06 adds Move to Session to the group rows in these two places.
- `open_move(pane, tabs)` opens the session list and comes back to `pane`.
- `open_group_rename(group, back)` and `open_group_chooser(tabs, back)` take the
  dialog and focus to return to, or `None` for the editor.
- `start_tab_close(tabs, section, pane)` closes tabs in order. With a
  `section`, a tab that has left it is skipped.
- `PlacementRequest::Dissolve` and `RenameGroup` have senders now, so no
  `expect(dead_code)` is left from stage 02.

## Validation record

Status: implemented on `stage/tabs_pane` at `0.4.0-dev.5` (`ede --version`
reports `ede 0.4.0-dev.5`). The live checks are in
[stage 08](08_integrated_live_acceptance.md#validation-record).

Tests are inline in the file they test. `tabs` below is `app::tabs`, `draw` is
`ui::tabs`, `rename` is `app::groups::rename`, `dialogs` is `app::dialogs` and
`placement` is `editor::shared::placement`.

| Check | Evidence |
| --- | --- |
| C1 | `draw`: `the_pane_looks_as_specified`, `the_frame_follows_the_list`, `choosing_keeps_the_size`, `the_title_tells_how_to_choose`, `the_tab_count_needs_room`, `a_session_without_tabs_has_an_empty_pane`. |
| C2 | `draw`: `the_pane_looks_as_specified`, `rows_show_pins_and_groups`, `rows_show_the_tabs_markers`, `rows_use_the_groups_colors`, `a_long_name_is_cut_before_its_notes`, `a_large_session_scrolls`. |
| C3 | `tabs`: `one_row_is_highlighted_and_the_keys_move_it`, `paging_ends_on_a_row`. |
| C4 | `tabs`: `enter_and_double_click_switch_only_to_a_tab`, `a_double_click_works_in_a_scrolled_list`, `a_double_click_stays_on_its_row`; `placement`: `switching_from_the_pane_expands_the_group`. |
| C5 | `tabs`: `a_row_has_exactly_the_buttons_that_apply`; `draw`: `the_pane_looks_as_specified`. |
| C6 | `tabs`: `a_button_acts_on_the_highlighted_tab`, `a_change_is_asked_for_once`; `placement`: `the_pane_places_tabs`, `a_stopped_close_returns_to_the_pane`; `runtime`: `a_refused_pin_keeps_the_tabs_pane`. |
| C7 | `tabs`: `a_heading_acts_on_its_section`; `placement`: `a_dissolved_section_includes_unseen_tabs`, `close_group_spares_a_later_tab`, `a_stopped_close_returns_to_the_pane`. |
| C8 | `tabs`: `multi_select_toggles_boxes`, `a_double_click_stays_on_its_row`; `draw`: `the_pane_looks_as_specified`. |
| C9 | `tabs`: `a_heading_checks_its_tabs`. |
| C10 | `tabs`: `a_selection_has_exactly_the_buttons_that_apply`, `a_mixed_selection_is_not_moved`. |
| C11 | `tabs`: `a_button_acts_on_the_checked_tabs`; `placement`: `the_pane_places_tabs`. |
| C12 | `tabs`: `checks_last_as_long_as_multi_select`; `placement`: `a_stopped_close_returns_to_the_pane`; `dialogs`: `close_tabs_runs_the_checked_batch_and_stops_on_cancel`. |
| C13 | `draw`: `the_border_names_the_target`. |
| C14 | all of `rename`; `placement`: `a_group_is_renamed_from_the_pane`. |
| C15 | `tabs`: `the_pane_follows_another_window`, `a_return_to_the_pane_catches_up`. |
| C16 | `draw`: `narrow_panes_use_short_labels`, `the_smallest_window_shows_the_row`. |
| C17 | `tabs`: `the_unbound_commands_act_on_the_row`, `one_row_is_highlighted_and_the_keys_move_it` (wheel), `a_heading_checks_its_tabs` (Select All); the earlier tests of Tab Details, the batch close and the move in `dialogs`, `app::sessions` and `tests/terminal.rs`, adapted to the new buttons. |
| C18 | `tests/terminal.rs`: `the_tabs_pane_pins_groups_renames_and_closes`. |
| Regression | `cargo fmt --check`, clippy without warnings, and the workspace tests with 256 file descriptors pass on Linux. |

Mutation checks, each on an isolated copy. The named test fails:

| Mutation | Fails |
| --- | --- |
| The pane always has the window's height, or no least height | C1, `the_frame_follows_the_list` |
| Its height leaves out the blank lines, or a second row of buttons | C1, `choosing_keeps_the_size` |
| Close with Multi Select off uses the checks from before | C6, `a_button_acts_on_the_highlighted_tab` |
| Close N includes the keyboard's unchecked row | C11, `a_button_acts_on_the_checked_tabs` |
| Move to Session accepts a mixed selection | C10, `a_mixed_selection_is_not_moved` |
| Pin is offered when any checked tab is ungrouped | C10, `a_selection_has_exactly_the_buttons_that_apply` |
| Enter on a heading switches to its first tab | C4, `enter_and_double_click_switch_only_to_a_tab` |
| A clicked row is scrolled to the middle | C4, `a_double_click_works_in_a_scrolled_list` |
| The second click is on what the pointer is over | C4 and C8, `a_double_click_stays_on_its_row` |
| A change can be asked for again while it is made | C6, `a_change_is_asked_for_once` |
| The pane does not wait for an answer | C6, `a_refused_pin_keeps_the_tabs_pane` |
| A failure is dropped when a dialog was opened meanwhile | C6, `a_change_is_asked_for_once` |
| The click on a row that is gone still counts | C4, `a_double_click_stays_on_its_row` |
| A close that stops highlights the tab, not the section | C7, `a_heading_acts_on_its_section` |
| Close Group closes tabs that left the group | C7, `close_group_spares_a_later_tab` |
| Space does nothing while Multi Select is off | C12, `checks_last_as_long_as_multi_select` |
| The checks of closed tabs stay | C15, `the_pane_follows_another_window` |
| The earlier of two nearest rows becomes current | C15, `the_pane_follows_another_window` |
| The buttons always have their full labels | C16, `narrow_panes_use_short_labels` |
| The name is not selected on opening | C14, `the_dialog_opens_with_the_name_selected` |
| The name another window gave is not loaded | C14, `a_name_changed_elsewhere_is_loaded` |
