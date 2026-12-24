# 04 — Tab strip

Stage version `0.4.0-dev.4`. Base `feat/tab-grouping` with stages 01–03
merged. Implementation branch `stage/tab_strip` when authorized.

## Outcome

The tab strip shows pinned tabs in a fixed area at the left and each group as
a colored chip followed by its tabs. Clicking a chip collapses or expands the
group in this window. Previous and Next tab, the tab shown after a close and
every route that activates a tab respect collapsed groups. A window whose
tabs are all folded away shows the empty-session screen.

## Layout

The strip is the first row left of the header buttons, as today. `W` is its
width in cells up to, and not including, the divider before the header
buttons. The narrowest strip is today's minimum of 12 cells. From the left:
the pinned area, then the scrolling area.

```text
│▪main.rs│▪lib.rs║    │ Docs ▸ │README.md ×│notes.txt ×│ Build ▸ │Cargo.toml ×│     6›│ [Session 1] [Tabs] [Menu] [Quit]
───────────────────────━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━─────────────────────────────────────────
```

### Pinned area

- Present only when the session has pinned tabs.
- A pinned heading is `▪` in blue 32 followed by the tab's label (markers,
  then name). The heading, `▪` included, is at most 12 cells; the label is
  cut with `…` at the end so markers survive. It has no trailing space and no
  `×`. The area starts with the strip's leading `│`, headings are separated
  by `│`, and `║` ends the area in place of the last divider.
- The area, from the leading `│` through `║`, is at most `W / 2` cells,
  rounded down, and never scrolls:
  1. Headings at up to 12 cells, if that fits.
  2. Otherwise labels shrink evenly, the longest first, to no less than 4
     cells.
  3. Otherwise the first `k` pinned tabs are shown, `k` as large as fits with
     4-cell labels and a slot `▪+N` for the `N` that are not shown. Cells
     left over go back to the shown labels one at a time, first heading
     first. When the active tab is pinned and would not be shown, it takes
     the last shown heading's place.
  4. When not even one heading fits beside the slot, the area is the slot
     alone, written `▪N` with `N` the number of pinned tabs.
- The active pinned heading is bold reverse video, including its `▪`. In the
  slot-alone form the slot is bold reverse video while the active tab is
  pinned.

Eight pinned tabs in a strip of 86 cells (the area is 43):

```text
│▪main…│▪lib.…│▪app…│▪ui.…│▪con…│▪tod…│▪+2║ Docs 2 ▾ │NOTES.md ×│                     │ [Session 1] [Tabs] [Menu] [Quit]
───────────────────────────────────────────━━━━━━━━━━━──────────────────────────────────────────────────────────────────
```

### Scrolling area

- Holds, in display order, each group's chip followed by its tabs when the
  group is expanded, then the ungrouped tabs. Unpinned headings are drawn as
  today (label, space, `×`, divider; up to 30 cells, shrinking to 16).
- **Chip.** A space, the group name, a space, `▸`, a space when expanded
  (` Docs ▸ `); a space, the name, a space, the tab count, a space, `▾`, a
  space when collapsed (` Build 3 ▾ `); bold black on the group's color,
  then a divider. A collapsed chip shows `!` before the name when any of its
  tabs needs attention and `*` when any is modified (`!` first when both).
- **Fitting.** When the items do not all fit, heading labels shrink to 16
  cells as today; then chip names shrink evenly to no less than 8 cells, cut
  with `…`; then a window of items is shown with counted arrows. As today,
  the window never starts further right than the first position from which
  the last item still fits. In a strip too narrow for arrows no arrows are
  drawn, as today, and the item that must be shown is cut to the cells left,
  a chip name down to one cell.
- **Scroll units.** An expanded chip and its first heading scroll together
  as one unit. A collapsed chip is a unit. Every other heading is a unit.
  The wheel over any part of the strip and a click on an arrow scroll by one
  unit, as today, without switching tabs.
- **Arrows.** While items are hidden, a slot of five cells follows `║` (or
  starts the strip when nothing is pinned): `‹`, up to three digits, and the
  first item's left divider. The right arrow is up to three digits and `›`.
  The count is the number of tabs hidden on that side: one per hidden
  heading plus the tab count of each hidden collapsed chip. Whether arrows
  fit is decided once for three-digit counts, as today for two.
- Switching tabs brings the active tab's heading into view, and its chip
  with it when it is the group's first tab.
- Using a chip leaves the strip where it is, also when a group's tabs are the
  first that do not fit. It moves only as far as it must to keep the chip in
  view, an expanded one with its first heading, or to show another tab that
  became active. An active tab that the group's headings push out of view
  stays active, and the next switch shows its heading again.

```text
│▪main.rs│▪lib.rs║  ‹3│build.rs ×│ci.yml ×│app.rs ×│ui.rs ×│config.toml ×│todo.md ×│  │ [Session 1] [Tabs] [Menu] [Quit]
───────────────────────━━━━━━━━━━━━━━━━━━━━─────────────────────────────────────────────────────────────────────────────
```

### Group rule

The rule row under the strip is drawn as `━` in the group's color from under
the chip's first cell through the divider after the group's last shown
heading, or after the chip when collapsed. When the chip is scrolled out of
view the rule starts under the group's first shown heading, as under
`build.rs` and `ci.yml` above. Everywhere else the rule is unchanged.

```text
│▪main.rs│▪lib.rs║    │ Docs ▸ │README.md ×│notes.txt ×│ Build 3 ▾ │app.rs ×│       3›│ [Session 1] [Tabs] [Menu] [Quit]
───────────────────────━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━────────────────────────────────────────────────────
```

### Colors

Indices 0 to 7 map to the 256-color shades 69, 178, 71, 167, 175, 140, 80
and 209. Chip text is bold black. The group is always also identified by its
name and arrow, so color is never the only cue.

## Collapse and expand

The window's collapsed set for the session comes from
[stage 02](02_placement_model.md#windows).

- **Collapse.** Left click on an expanded chip, or `collapse_tab_group`,
  collapses the group. If it holds the active tab, the window switches to the
  next visible tab after the group in display order, or else the nearest
  visible tab before it. If there is none, the active tab is parked as on a
  tab switch and the window shows no tab ([below](#no-tab-shown)).
- **Expand.** Left click on a collapsed chip expands the group. The active
  tab stays as it is, with its content, caret and current match, and typing
  goes on in it. While no tab is shown, the group's first tab is shown
  ([below](#no-tab-shown)).
- **Invariant.** The active tab is never in a collapsed group.

`collapse_tab_group`, label **Collapse Tab Group**, joins **Menu → Tabs**
with no default key. On an ungrouped or pinned active tab it reports `NAME is
not in a group.` Expanding from the keyboard is done by opening one of the
group's tabs from the Tabs pane.

### Which tab is shown

Two kinds of code choose the active tab. An **explicit request** names one
tab; if that tab is in a collapsed group, the group expands first. A
**fallback** picks a tab because the shown one went away; it considers
visible tabs only, keeps the rule it has today among them, and never expands
a group. When a fallback finds no visible tab the window shows no tab.

| Path | Kind |
| --- | --- |
| Enter or double-click in the Tabs pane; a click on a heading | Explicit |
| Open or the folder panel on a file that is already open | Explicit |
| A search result, and Previous or Next match moving into another tab | Explicit |
| Opening a saved-version comparison, returning to its source, and the jump to a tab with a save conflict | Explicit |
| Close Session's Save Individually showing a scratch | Explicit |
| The unsaved-changes prompt of a batch close, or of Close Tab on a tab that is not active | No tab is switched and no group expands; the prompt names the tab, as today |
| A batch close removes the active tab | Fallback; Close Tabs to the Left or Right first prefers its target tab when that is visible ([stage 03](03_group_chooser_and_commands.md#close-tabs-to-the-left-and-right)) |
| Attaching to a session whose focus tab exists | Explicit: the focus tab, expanding its group even when saved as collapsed |
| A placement change, here or in another window, that puts the active tab into a group collapsed in this window | The group expands; the tab stays active |
| Expanding a group from its chip or its menu | The active tab stays active |
| Previous and Next tab (F7, F8) | Walk visible tabs in display order and wrap; nothing with no visible tab |
| The active tab closes | Fallback |
| Another window closes or moves the active tab; this window moves it | Fallback |
| A tab fails to open and is dropped | Fallback |
| Attaching to a session with no usable focus tab; startup without a requested tab | Fallback: the first visible tab |
| No tab is shown and a visible tab exists | Fallback: the first visible tab in display order is shown as soon as one exists, whether it was opened here, added by another window, or made visible by expanding its group or by a placement change (Remove from Group, Ungroup All, or a move into a group that is expanded in this window) |

A scratch shown by Save Individually stays active afterwards if it survives,
with its group expanded.

### No tab shown

```text
│ Build 3 ▾ │                                                                         │ [Session 1] [Tabs] [Menu] [Quit]
─━━━━━━━━━━━━───────────────────────────────────────────────────────────────────────────────────────────────────────────
   Open File (Ctrl+O)
   New Scratch (Ctrl+N)
```

The content area is the empty-session screen with **Open File** and **New
Scratch**; the strip shows the chips instead of `No open tabs`; the status
row shows no error. Commands that need an active tab behave as in an empty
session. The Tabs button and pane work, and opening any tab from the pane
expands its group and shows it. A window that quits in this state leaves the
session without a focus tab; the next attach uses the fallback.

## Mouse

| Target | Left click |
| --- | --- |
| Pinned heading | Switch to the tab |
| `▪+N` or `▪N` slot | Open the Tabs pane |
| Chip | Collapse or expand |
| Heading label, `×`, arrows | As today |

A press on one target released on another does nothing, as today. Right
click is stage 07.

## Acceptance and checks

| Check | Criterion |
| --- | --- |
| C1 | Layout fixtures at 120, 100, 80, 60 and 40 columns and at the 12-cell minimum strip, for: no pins or groups (identical to stage 03 output), two pinned and two groups, eight pinned, twelve groups, 150 tabs. Each follows the rules above cell for cell; the mockup rows in this file are among them. |
| C2 | The pinned area never exceeds half the strip counting its dividers, never scrolls, shows the active pinned tab whenever any heading is shown, and its slot counts the pinned tabs not shown; the slot-alone form appears when no heading fits and is bold reverse video while the active tab is pinned. |
| C3 | Pinned labels keep markers when cut; wide characters are never split. |
| C4 | Chips: expanded and collapsed forms, count, `!` and `*` on a collapsed chip, name shrinking, color per index. |
| C5 | Scroll units and arrow counts: an expanded chip never scrolls apart from its first heading; counts equal hidden tabs including those behind hidden collapsed chips; three-digit counts fit the slot; wheel and arrow clicks move one unit; switching brings the active heading into view; using a chip moves the strip only as far as the chip needs, with its first heading when expanded, or the tab that is shown instead. |
| C6 | The group rule spans exactly the specified cells, for expanded, collapsed and partly scrolled groups, and adjacent groups meet without a gap. |
| C7 | Collapsing a group without the active tab hides its headings only. Collapsing the active tab's group switches to the next visible tab, else the nearest before, else shows no tab; the parked tab keeps its caret, selection, undo history and unsaved edits. |
| C8 | Expanding from the chip or its menu leaves the active tab, its content, caret and current match as they are, wherever that tab sits, and typing can go on. With no tab shown it shows the group's first tab. |
| C9 | One test per row of the table in *Which tab is shown*: each explicit path expands the group before showing the tab; each fallback picks a visible tab, never expands a group, and shows no tab when none is visible. |
| C10 | With every tab in a collapsed group: F7, F8 and Ctrl+W do nothing; polling does not show a collapsed tab; Ungroup All, Remove from Group, another window moving a tab into a new group and a tab added by another window each make a tab visible and it is shown; quitting and relaunching returns to the same screen. |
| C11 | No tab shown: screen, strip and status row as specified; Open File and New Scratch work and the new tab is shown. |
| C12 | Collapsed state is per window: two windows on one session collapse different groups; each keeps its own; a third window starts from the last saved flags; relaunch restores them. |
| C13 | Hit testing: every target in the mouse table, at each fixture width; a click on the divider or rule does nothing. |
| C14 | `collapse_tab_group` from the Actions menu and a user binding. |
| C15 | PTY: pin a tab, create a group, click its chip to collapse and expand, scroll the strip with the wheel while the pinned heading stays, relaunch and find the collapsed group still collapsed. |
| Regression | `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`; the 150-tab budget test of stage 01 still passes with ten groups. |

Mutation check: let the close fallback consider collapsed tabs and confirm
C9 fails; drop the expansion from one explicit path and confirm its C9 test
fails.

Live checks pending for stage 08: the eight colors under bold black text on
dark and light themes in macOS Terminal, iTerm2 and Ubuntu Ptyxis; `▪`, `║`,
`▸`, `▾` and `━` glyph widths in those terminals' default fonts; chip clicks
with mouse reporting on.

## Implementation notes and amendments

### Very narrow strips

In two cases the approved rules cannot all hold, and one gives way:

- **A chip and its first heading beside the arrows.** *Scroll units* keeps the
  two together, and arrows are drawn at the same widths as today. A scrolling
  area of 11 to 17 cells (13 to 18 with counts of three digits) holds arrows
  but not both items beside them. The strip of the example session has 13 at
  60 columns. There the two scroll one after the other, so every tab and chip
  can still be reached: `║  ‹2│ … ▸ │7›│`, then `║  ‹2│Ca… ×│6›│`. When only
  the chip of a shown tab is out of view, the left arrow is a bare `‹`, as no
  tab is hidden. Without arrows, under 9 cells (10 with no pinned tabs), they
  are shown in turn too. The user chose to show the two in turn on 2026-12-22
  ([overview decision 34](overview.md#decisions)).
- **100 or more pinned tabs in a strip of 11 cells.** `│▪150║` is one cell over
  the half, so the area drops its leading `│`.

A strip has 11 cells, one fewer than *Layout* says, at 40 columns with a long
session name, as before this stage.

### Strip

- **Arrow beside pinned tabs.** `‹3` stands against its divider, as in the
  example row. Without pinned tabs it keeps to the strip's edge, as before.
- **When arrows are drawn.** As before this stage: when the scrolling area
  holds two arrows and a heading of three cells. The arrows are measured for
  the widest count that the session's tabs can reach, at least two digits, so
  that a strip without pins or groups stays as it was.
- **Narrow chips.** Below the size of ` … ▸ ` the blanks around a chip go
  first, then its marks, its name, and its count.
- **Markers on a chip.** `!` and `*` stand together before the name and are
  followed by a space, as in ` !* Build 2 ▾ `.
- **Rule.** The colored part ends under the divider after the last shown item,
  also when that is the divider before the header buttons.
- **Keyboard.** Chips and the slot take the focus like headings, and Enter or
  Space activates them. So a group can also be expanded from the keyboard at
  its chip, which keeps the focus.

### Which tab is shown

- **One place expands groups.** `settle_shown` in `editor::shared::shown` runs
  after every action and every poll. It expands the active tab's group, or
  shows the first visible tab when none is shown. An explicit request only has
  to activate its tab. The mutation check that drops the expansion
  therefore breaks every explicit path at once.
- **Changes that arrive together.** When another window closes the active tab
  and regroups its neighbor in one step, the fallback looks at the groups as
  they will be.
- **Status row.** With no tab shown it says why: `Build collapsed · 3 tabs`, or
  `N tabs in collapsed groups` for several groups. A report of the change that
  makes a tab visible, such as `Removed b from Build`, stays on that tab.
- **Expanding keeps the active tab.** Until `0.4.0-dev.10` it switched to the
  group's first tab. The user changed that after using it
  ([decision 35](overview.md#decisions)).
- **The strip's place.** The window holds the strip while the editor collapses
  or expands a group, also when every tab fits before. Once every tab fits
  again it lets go, so a narrower window follows the active tab.
- **Typing after a chip.** Only when the chip changes which tab is shown is input
  ignored until the editor has answered, as with every switch of tabs.

### For later stages

- `Action::CollapseGroup` collapses or expands a group and switches tabs as
  described above. It replaces the `Collapse` placement request.
- `GroupSummary::collapsed` is this window's flag, for the note in the Tabs
  pane.
- Activating a tab from the pane needs nothing more than `Action::Switch`.
- The strip's targets are `Control::TabGroup`, `Control::TabPins` and, for
  pinned tabs too, `Control::Tab`. Stage 07 opens its menus on them.
- Showing the target of Close Tabs to the Left or Right when the active tab was
  closed is still left to stage 07, which adds other targets.
- Still without a sender, each with an `expect(dead_code)`: `Dissolve`,
  `RenameGroup` and `Section`.

## Validation record

Status: implemented on `stage/tab_strip` at `0.4.0-dev.4` (`ede --version`
reports `ede 0.4.0-dev.4`). The live checks are in
[stage 08](08_integrated_live_acceptance.md#validation-record).

Tests are inline in the file they test. `strip` below is `ui::strip`, `shown`
is `editor::shared::shown` and `groups` is `app::groups`.

| Check | Evidence |
| --- | --- |
| C1 | `strip`: `strips_at_each_width`, `the_specified_rows_are_drawn`, `every_strip_follows_the_rules`, `a_window_shows_as_many_units_as_fit`, `a_narrow_strip_shows_a_chip_and_its_heading_in_turn`. Without pins or groups, the rows and targets of 11,988 layouts (3 to 150 tabs, 40 to 150 columns, at several scroll positions) are the same bytes as those of stage 03. |
| C2 | `strip`: `every_strip_follows_the_rules`, `the_active_pin_is_reversed`. |
| C3 | `strip`: `pinned_headings_shrink_and_keep_their_markers`. |
| C4 | `strip`: `chips_show_name_count_marks_and_color`, `sections_tell_width_changes_from_others`. |
| C5 | `strip`: `every_strip_follows_the_rules`, `the_strip_follows_the_active_tab`, `a_chip_keeps_the_strip_in_place`, `a_chip_does_not_bring_an_unchanged_active_tab_into_view`, `a_chip_brings_the_tab_shown_instead_into_view`, `a_group_expands_beside_its_chip`, `an_expanded_group_comes_into_view`, `a_chip_stays_in_view_beside_a_pinned_tab`, `a_group_that_fits_holds_nothing`. |
| C6 | `strip`: `every_strip_follows_the_rules`, `the_specified_rows_are_drawn`. |
| C7 | `shown`: `collapsing_the_active_group_shows_the_nearest_visible_tab`, `a_collapsed_tab_keeps_its_state`. |
| C8 | `shown`: `expanding_keeps_the_shown_tab`, `expanding_shows_a_tab_when_none_is_shown`, `a_match_stays_while_its_tab_is_shown`; `runtime`: `typing_is_ignored_only_during_a_toggle_that_switches`; `app::tab_menu`: `every_item_runs_on_the_menus_target`. |
| C9, explicit | `shown`: `switching_and_opening_expand_the_group`, `a_search_result_expands_the_group`, `conflict_routes_expand_the_group`, `save_individually_expands_the_group`, `attaching_shows_the_focus_tab_or_the_first_visible_one`, `grouping_the_active_tab_expands_the_group`. |
| C9, others | `shown`: `a_close_prompt_expands_nothing`, `previous_and_next_skip_collapsed_groups`, `fallbacks_show_visible_tabs_only`, `a_fallback_follows_the_changes_that_came_with_it`, `the_first_tab_to_become_visible_is_shown`. |
| C10 | `shown`: `no_tab_is_shown_while_every_group_is_collapsed`, `the_first_tab_to_become_visible_is_shown`, `a_report_goes_to_the_tab_that_is_shown`. |
| C11 | `shown`: `a_file_or_scratch_can_be_opened_with_no_tab_shown`; `strip`: `the_specified_rows_are_drawn`. |
| C12 | `shown`: `each_window_shows_its_own_tabs`. |
| C13 | `strip`: `every_target_can_be_clicked`, `chips_and_the_slot_work_from_the_keyboard`, `a_chip_keeps_the_focus_when_it_shows_a_tab`; `groups`: `a_chip_waits_for_an_open_question`. |
| C14 | `groups`: `the_commands_run_from_the_menu_and_a_user_binding`, `commands_for_a_tab_do_nothing_when_none_is_shown`. |
| C15 | `tests/terminal.rs`: `a_chip_collapses_its_group_and_a_relaunch_keeps_it`. |
| Regression | `tests/terminal.rs`: `a_full_session_with_pins_and_groups_keeps_foreground_budget` (named `…_with_ten_groups_…` until stage 08 added the pins), beside the test of stage 01. |

Mutation checks, each on an isolated copy. The named test fails:

| Mutation | Fails |
| --- | --- |
| The close fallback considers collapsed tabs | C9, `fallbacks_show_visible_tabs_only`, and C7 |
| The active tab's group is not expanded | C9, all six explicit tests |
| Nothing is settled after an action | C9, `switching_and_opening_expand_the_group` |
| Nothing is settled after a poll | C9, `a_search_result_expands_the_group` |
| F7 and F8 stop at collapsed tabs | C9, `previous_and_next_skip_collapsed_groups` |
| The fallback for a tab that left considers collapsed tabs | C9, `fallbacks_show_visible_tabs_only` |
| That fallback uses the places before the change | C9, `a_fallback_follows_the_changes_that_came_with_it` |
| A failed open shows a collapsed tab | C9, `fallbacks_show_visible_tabs_only` |
| The first tab counts as the first visible one | C10, `no_tab_is_shown_while_every_group_is_collapsed` |
| Expanding shows the group's first tab instead of the active one | C8, `expanding_keeps_the_shown_tab` |
| Expanding shows none when none was shown | C8, `expanding_shows_a_tab_when_none_is_shown` |
| Any use of a chip ends the current match, or none does | C8, `a_match_stays_while_its_tab_is_shown` |
| Input is ignored after every use of a chip, or after none | C8, `typing_is_ignored_only_during_a_toggle_that_switches` |
| A paste on its way goes on after a chip that shows another tab | C8, `typing_is_ignored_only_during_a_toggle_that_switches` |
| Pinned headings take the whole strip | C2, `every_strip_follows_the_rules` |
| The active pinned tab is not kept | C2, `every_strip_follows_the_rules` |
| A hidden collapsed chip counts one tab | C5, `every_strip_follows_the_rules` |
| A chip always scrolls apart from its first heading | C5, `every_strip_follows_the_rules` |
| They never do, however narrow the strip | C1, `strips_at_each_width` |
| Arrows need room for a chip | C1, `strips_at_each_width` |
| No arrow leads back to a chip that is alone out of view | C1, `a_narrow_strip_shows_a_chip_and_its_heading_in_turn` |
| The scroll position ignores that a chip is on its own | C13, `every_target_can_be_clicked` |
| The rule stops before the last divider | C6, `every_strip_follows_the_rules` |
| A chip always brings the active tab into view | C5, `a_chip_does_not_bring_an_unchanged_active_tab_into_view` |
| A chip never does | C5, `a_chip_brings_the_tab_shown_instead_into_view` |
| The strip is held only while some tab does not fit | C5, `a_group_expands_beside_its_chip` |
| It lets go before the editor has expanded the group | C5, `a_group_expands_beside_its_chip` |
| It holds its place although the expanded chip leaves the view | C5, `an_expanded_group_comes_into_view` |
| It follows a pinned tab that is shown instead, which has no place in it | C5, `a_chip_stays_in_view_beside_a_pinned_tab` |
| A chip works while a question is open | C13, `a_chip_waits_for_an_open_question` |
| A chip used from the keyboard loses the focus | C13, `chips_and_the_slot_work_from_the_keyboard` |
| It loses the focus when no tab was shown before, or keeps it when another tab appears | C13, `a_chip_keeps_the_focus_when_it_shows_a_tab` |

Linux container (Rust 1.100.0): `cargo fmt --check`, `cargo clippy
--workspace --all-targets --locked -- -D warnings` and `cargo test --workspace
--locked` with `ulimit -Sn 256` pass.

### Review

One independent review pass per `REVIEW.md` found no defect that puts data at
risk. It found that a strip with groups gave up its arrows at widths where one
without groups keeps them, that a chip used from the keyboard lost the focus,
and that three behaviors had no test. A second pass over the fixes found that
no arrow led back to a chip that was alone out of view, and that the tests for
a moved tab passed when the fallback considered collapsed tabs. A third pass
over the last commit found one wrong number in the notes above. The automated
review of the pull request found that a chip still lost the focus when no tab
was shown before. All are fixed.

Pending for stage 08: the live checks listed under *Acceptance and checks*.
