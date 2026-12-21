# 05 — Tabs pane

Stage version `0.4.0-dev.5`. Base `feat/tab-grouping` with stages 01–04
merged. Implementation branch `stage/tabs_pane` when authorized.

## Outcome

The Tabs pane is rebuilt so that it is always clear what a button will act
on. A **Multi Select** switch chooses between one highlighted row and checked
rows; the two never mix. Pinned tabs and groups are shown as trees above the
ungrouped tabs. The pane gains Pin, Unpin, Add to Group, Ungroup, Rename
Group, Ungroup All, Close Group, Unpin All and Close Pinned, keeps Details,
switching, Move to Session and Close with their existing flows, and uses the
window's full height.

What goes away: the `>` marker, the **Switch** button, and checkboxes while
Multi Select is off.

## Frame

- Width as today: the window's width, at most 76, less 4. Height: the
  window's height less 2, with no 22-row cap.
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
| C1 | Frame: full window height at 24, 40 and 60 rows; width unchanged; blank rows dropped under 12 rows; titles and their fallback; the tab count in the top row and its omission when the row is full; the pane for a session with no tabs. |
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

Live checks pending for stage 08: the pane at full height in macOS Terminal
and Ubuntu Ptyxis; reverse-video checkbox visibility on dark and light
themes; double-click timing.

## Implementation notes and amendments

None yet.

## Validation record

Pending. The stage is a design draft.
