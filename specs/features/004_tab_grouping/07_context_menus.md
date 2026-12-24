# 07 — Context menus

Stage version `0.4.0-dev.7`. Base `feat/tab-grouping` with stages 01–06
merged. Implementation branch `stage/tab_menus` when authorized.

## Outcome

Right-click on a tab heading or a group chip in the strip, or on a row of the
Tabs pane, opens a menu of the actions that apply to it. Shift+F10 opens the
same menu for the highlighted row in the Tabs pane, and the command
`tab_context_menu` opens it for the active tab. Every action already exists
from earlier stages; this stage adds the menus, and lets Close Tab and Close
Tabs to the Left and Right take a target other than the active tab.

## Menus

Items appear in this order. An item that does not apply is left out; nothing
is dimmed.

| Target | Items |
| --- | --- |
| Ungrouped tab | Pin Tab · Add to Group… · Close Tab · Close Tabs to the Left · Close Tabs to the Right |
| Grouped tab | Add to Another Group… · Remove from Group · Close Tab · Close Tabs to the Left · Close Tabs to the Right |
| Pinned tab | Unpin Tab · Close Tab |
| Private comparison tab | Close Tab · Close Tabs to the Left · Close Tabs to the Right |
| Group chip in the strip | Collapse Group or Expand Group · Rename Group… · Ungroup All · Close Group |
| Group row in the Tabs pane | Rename Group… · Ungroup All · Move to Session… · Close Group |
| Pinned row in the Tabs pane | Unpin All · Close Pinned |
| Checked tabs in the Tabs pane, Multi Select on | The actions of the pane's button row for the checked tabs, with their menu wording: Pin Tabs · Unpin Tabs · Add to Group… · Remove from Group · Move to Session… · Close N Tabs (singular wording for one checked tab) |

- **Close Tabs to the Left** and **to the Right** act only within the tab's
  own section, are never offered on a pinned tab, and are left out when
  that side of the section has nothing to close
  ([stage 03](03_group_chooser_and_commands.md#close-tabs-to-the-left-and-right)).
- Without a session, Pin Tab, Add to Group… and Move to Session… are left
  out.
- The menu is drawn like the folder panel's menu: a bordered box, the
  highlighted item in reverse video, Close items in the red close role.

```text
│▪main.rs│▪lib.rs║    │ Docs ▸ │README.md ×│notes.txt ×│ Build ▸ │Cargo.toml ×│     6›│ [Session 1] [Tabs] [Menu] [Quit]
───────────────────────━━━━━━━━━┌─────────────────────────┐━━━━━━━━━━━━━━━━━━━━─────────────────────────────────────────
  1 // main.rs                  │ Add to Another Group…   │
  2                             │ Remove from Group       │
  3                             │ Close Tab               │
  4                             │ Close Tabs to the Right │
  5                             └─────────────────────────┘
```

`README.md` is the first tab of Docs, so Close Tabs to the Left is left out.
Close Tabs to the Right would close `notes.txt` and nothing else.

## Opening

- **Strip, right-click.** A right-button press and release on the same
  pinned heading, unpinned heading (label or `×`) or chip opens that
  target's menu at the pointer, shifted to stay on screen. It does not
  switch tabs, close anything or toggle the chip. On the arrows, the `▪+N`
  slot, empty strip space and the header buttons a right-click does nothing.
- **Tabs pane, right-click.** With Multi Select off, a right-click on a tab,
  group or Pinned row highlights the row and opens its menu at the pointer.
  On blank rows and buttons it does nothing.
- **Tabs pane, Shift+F10.** `tab_context_menu` is bound to Shift+F10 in the
  `dialog` context. In the Tabs pane with Multi Select off and the list
  focused it opens the highlighted row's menu just below that row. In other
  dialogs it does nothing.
- **Multi Select on.** A right-click on a checked row, or Shift+F10 with the
  list focused and at least one tab checked, opens the menu for the checked
  tabs: at the pointer, or below the keyboard's row. Its items follow the
  presence rules of the pane's buttons
  ([stage 05](05_tabs_pane.md#multi-select-on)), including the Move refusal
  for a mixed selection. A right-click on an unchecked row, a group row or a
  Pinned row does nothing, and does not change any box
  ([overview decision 16](overview.md#decisions)).
- **Over the pane.** A menu opened in the Tabs pane is drawn over it. The
  pane stays visible underneath and keeps its mode, checks, current row and
  scroll position while the menu is open and after it closes.
- **Editor.** `tab_context_menu`, label **Tab Context Menu**, is in **Menu →
  Tabs** with no default key outside dialogs. It opens the active tab's menu
  below its heading. If the strip was scrolled so that the heading is out of
  view, the strip first scrolls it into view. For a pinned tab behind the
  `▪+N` or `▪N` slot the menu opens below the slot. With no tab shown it
  does nothing.
- With mouse capture off there are no right-clicks; the commands remain.

## Using

Up and Down move the highlight and wrap; Enter or a click runs the item;
Escape, a click outside or a right-click outside closes the menu and does
nothing else. While it is open, other input is not handled, as with the
folder menu. If the target tab or group disappears, or its placement
changes, while the menu is open, the menu closes.

## Actions

Each item runs the existing operation on the menu's target, which need not
be the active tab. The window's active tab does not change unless the action
itself changes it.

| Item | Runs |
| --- | --- |
| Pin Tab, Unpin Tab, Remove from Group | The placement change of [stage 02](02_placement_model.md#transactions), with its status text. |
| Add to Group…, Add to Another Group… | The [group chooser](03_group_chooser_and_commands.md#group-chooser) for the tab. It returns to where the menu was opened: the editor or the Tabs pane. |
| Close Tab | From the strip, the single-tab close that the heading's `×` runs today, for that tab, with its unsaved-changes prompt. From a pane menu, the pane's Close for that row: a cancelled or failed close returns to the pane with the row highlighted. |
| Close Tabs to the Left, to the Right | [Stage 03](03_group_chooser_and_commands.md#close-tabs-to-the-left-and-right) with the menu's tab as the target. A completed batch returns to the editor. A cancelled or failed one returns to where the menu was opened. When the active tab was closed, the window shows the target tab if it is visible, and otherwise a visible tab chosen as after any close; a target inside a collapsed group stays collapsed. |
| Collapse Group, Expand Group | The chip click of [stage 04](04_tab_strip.md#collapse-and-expand). |
| Rename Group… | The [rename dialog](05_tabs_pane.md#rename-group), returning to the opener. |
| Ungroup All, Unpin All | As the pane's buttons. |
| Close Group, Close Pinned | The batch close of the section's tabs. A completed batch returns to the editor; a cancelled or failed one returns to the opener. |
| Move to Session… | From a group row, the [group move](06_group_move.md). From the checked-tabs menu, the pane's move of the checked tabs. |
| Pin Tabs, Unpin Tabs, Close N Tabs and the other checked-tabs items | The pane's buttons of [stage 05](05_tabs_pane.md#multi-select-on). |

## Acceptance and checks

| Check | Criterion |
| --- | --- |
| C1 | The item list for every target in the table, with and without a session, and with each side of Close Tabs to the Left and Right empty in turn. No dimmed item exists. |
| C2 | Strip right-click: opens on pinned headings, unpinned headings, `×` and chips; does not switch, close or toggle; does nothing on arrows, slot, empty space and header buttons; a press and release on different targets does nothing. |
| C3 | Placement at the pointer and fitted at the right and bottom edges, at 120, 60 and 40 columns. |
| C4 | Pane, Multi Select off: right-click highlights the row first; Shift+F10 opens below the highlighted row; nothing opens on blank rows; Shift+F10 in another dialog does nothing. Multi Select on: the menu opens from a checked row and from Shift+F10 with a tab checked, lists exactly the button row's actions, acts on the checked tabs, and nothing opens from an unchecked, group or Pinned row or with nothing checked. The pane underneath keeps its mode, checks, current row and scroll. |
| C5 | `tab_context_menu` from the Actions menu and a user binding opens the active tab's menu below its heading, scrolling the strip to it first when needed, below the slot for a pinned tab behind `▪+N`, and nothing with no tab shown. |
| C6 | Keyboard and mouse use: wrap, Enter, click, Escape, outside click, outside right-click. |
| C7 | Each item runs on the menu's target while a different tab is active, and the active tab stays unless it is closed or its group collapses. |
| C8 | Return paths: the chooser and the rename dialog opened from a strip menu return to the editor, and from a pane menu to the pane with the row highlighted. A cancelled batch close, and a cancelled Close Tab from a pane menu, return to their opener; a completed one returns to the editor. Close Tabs to the Right from a pane menu on a tab in a collapsed group closes only that group's later tabs, leaves the group collapsed and leaves the active tab as it was. |
| C9 | The menu closes when its target is closed, pinned or grouped by another window. |
| C10 | The folder panel's context menu and Shift+F10 there are unchanged. |
| C11 | PTY: right-click a heading, pin it from the menu; right-click a chip, collapse it; Shift+F10 in the Tabs pane, remove a tab from its group. |
| Regression | `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`. The README keymap-table test passes with `tab_context_menu`. |

Mutation checks: run a menu item on the active tab instead of the menu's
target and confirm C7 fails; let the Multi Select menu act on the row under
the pointer instead of the checked tabs and confirm C4 fails.

Live checks pending for stage 08: right-click delivery on headings and chips
with mouse reporting on in macOS Terminal, iTerm2 (which keeps right-clicks
unless configured) and Ubuntu Ptyxis; Shift+F10 delivery in the Tabs pane.

## Implementation notes and amendments

### Where the menu is

- **At the pointer.** The box starts on the row below the pointer, at its
  column, as in the picture above. The heading, the chip or the row that was
  clicked stays visible. Without room below it ends on the row above the pointer,
  and it moves left as far as it must. Only a window with too few rows on both
  sides makes it cover the pointer.
- **Below a row or a heading.** For Shift+F10 and `tab_context_menu` the same
  goes for the row, the heading or the slot. A pinned tab that has no heading,
  with either form of the slot, has its menu below the slot.
- **The document stays as it is.** A menu over the editor covers a part of it and
  changes nothing below. In particular the text keeps its syntax colors while
  the menu opens and closes.

### Using it

- **Keys.** Up, Down, Tab, Shift+Tab, Home, Enter and Escape, as in the folder
  menu.
- **Wording for one checked tab.** Pin Tab, Unpin Tab and Close 1 Tab. For
  checked tabs the item is Add to Group… also when they are grouped, since they
  need not share a group.
- **Colors.** Close items are red. All others have the default color.
- **When it closes by itself.** The menu of a tab closes when the tab is gone or
  has another placement, and so does the menu for the checked tabs when that
  happens to one of them. The menu of a group or of the pinned tabs closes when
  no tab is left there. Each closes when the window shows another session. Other
  changes leave it open, with the items that apply then.
- **Changed items.** A press on an item is dropped when the items change before
  its release.
- **Double-clicks.** The second click of a double-click on an item does nothing.
  What the item opened, or the pane that the menu covered, is under the pointer
  by then, and in a small window that can be a button such as Close.
- **Multi Select on.** A right-click on a checked row leaves the keyboard's row
  where it is. A menu below that row follows it when another window closes its
  tab.
- **A close that waits for its answer.** Nothing has a menu until then.

### Close Tabs to the Left and Right

- **The tab shown.** `GuardInSection` names the menu's tab. When the close that
  it guards takes the active tab, the window shows that tab. Without it the
  window would go on to the next visible tab, which can be in another section.
  When the active tab goes in another way, for example because another window
  closes it, a neighbor is shown as always.
- **Closed N tabs** is shown after these two from every opener. Close Group and
  Close Pinned say nothing, as from their buttons.
- **After an error.** Dismissing the error of a close that began in a pane menu
  returns to the list with the menu's row highlighted. After one that began with
  a button the focus is on that button, as before.

### The key

- Shift+F10 in the `dialog` context yields to a dialog shortcut that a
  configuration written before this version gives the same key. Without that such
  a configuration would not load.

### For later stages

- `app::tab_menu` holds the menu and its actions, `ui::tab_menu` its geometry and
  drawing. `app::tabs::Target` decides what applies to a row or to the checked
  tabs, for the pane's buttons and for the menus.
- `AppState::surface` is the dialog on the screen: the open one or, under a
  context menu, the Tabs pane or nothing.

## Validation record

Status: implemented on `stage/tab_menus` at `0.4.0-dev.7` (`ede --version`
reports `ede 0.4.0-dev.7`). The live checks are in
[stage 08](08_integrated_live_acceptance.md#validation-record).

Tests are inline in the file they test. `menu` below is `app::tab_menu`, `draw`
is `ui::tab_menu`, `window` is `editor::shared::placement`, which runs a window's
two sides, `keys` is `settings::keys` and `runtime` is `runtime`.

| Check | Evidence |
| --- | --- |
| C1 | `menu`: `a_tab_offers_exactly_what_applies`, `a_section_offers_its_own_actions`, `the_checked_tabs_have_a_menu_of_their_own`, `items_that_close_tabs_are_red`. |
| C2 | `menu`: `a_right_click_in_the_strip_opens_the_menu_of_what_it_is_on`, `a_right_click_elsewhere_in_the_header_does_nothing`. |
| C3 | `menu`: `a_menu_in_the_strip_is_below_the_pointer_and_on_the_screen`, `a_menu_in_the_pane_is_beside_the_pointer_and_on_the_screen`; `draw`: `the_box_is_below_its_row_or_above_it`. |
| C4 | `menu`: `a_right_click_in_the_pane_highlights_the_row_first`, `shift_f10_opens_the_menu_below_the_highlighted_row`, `the_checked_tabs_have_a_menu_of_their_own`, `the_checked_tabs_menu_acts_on_the_checked_tabs`, `a_menu_does_not_scroll_the_list`, `shift_f10_does_nothing_in_other_dialogs`; `keys`: `the_tab_menu_key_yields_to_an_older_dialog_shortcut`. |
| C5 | `menu`: `the_command_opens_the_active_tabs_menu_below_its_heading`, `the_command_opens_below_the_slot_for_a_pinned_tab_without_a_heading`; `app::groups`: `commands_for_a_tab_do_nothing_when_none_is_shown`. |
| C6 | `menu`: `the_keys_choose_an_item`, `the_mouse_chooses_an_item`, `a_click_outside_only_closes_the_menu`, `a_double_click_on_an_item_runs_it_once`. |
| C7 | `menu`: `every_item_runs_on_the_menus_target`, `the_checked_tabs_menu_acts_on_the_checked_tabs`, `collapsing_from_the_menu_holds_the_strip`; `window`: `the_strip_menu_changes_other_tabs`. |
| C8 | `menu`: `every_item_runs_on_the_menus_target` (the chooser and the rename dialog), `a_stopped_close_returns_to_where_the_menu_was_opened`, `a_completed_close_returns_to_the_editor`; `window`: `closing_beside_a_tab_that_is_not_active`, `a_menu_close_asks_about_unsaved_tabs`, `a_batch_shows_its_tab_only_for_its_own_close`, `a_batch_that_closes_a_stream_shows_its_tab`; `runtime`: `a_refused_menu_action_returns_to_the_opener` (the editor is busy). |
| C9 | `menu`: `the_menu_follows_its_target`, `a_press_is_dropped_when_the_items_change`; `window`: `a_change_in_another_window_closes_the_menu`. |
| C10 | `app::folder`: `context_menu_opens_by_right_click_and_shift_f10` and the other tests of that menu, unchanged except that a second Shift+F10 is now checked to do nothing. |
| C11 | `tests/terminal.rs`: `context_menus_change_tabs_that_are_not_active`. |
| Regression | `cargo fmt --check`, clippy without warnings, and the workspace tests with 256 file descriptors pass on Linux. `runtime`: `a_context_menu_does_not_lay_the_document_out_again`. |

Mutation checks, each on an isolated copy. The named test fails:

| Mutation | Fails |
| --- | --- |
| A strip item acts on the active tab | C7, `every_item_runs_on_the_menus_target`, `the_strip_menu_changes_other_tabs` |
| A pane item acts on the active tab | C7, `every_item_runs_on_the_menus_target` |
| Close Tabs to the Left and Right act beside the active tab | C7, `every_item_runs_on_the_menus_target`; C8, `closing_beside_a_tab_that_is_not_active` |
| The Multi Select menu acts on the row under the pointer | C4, `the_checked_tabs_menu_acts_on_the_checked_tabs`, `the_checked_tabs_have_a_menu_of_their_own` |
| An empty side is offered | C1, `a_tab_offers_exactly_what_applies` |
| A pinned tab offers Close Tabs to the Left and Right | C1, `a_tab_offers_exactly_what_applies` |
| Move is offered for one tab, or on a chip | C1, `a_tab_offers_exactly_what_applies`, `a_section_offers_its_own_actions` |
| A chip always says Collapse Group | C1, `a_section_offers_its_own_actions` |
| One checked tab is named as several | C1, `the_checked_tabs_have_a_menu_of_their_own` |
| Close items are not red | C1, `items_that_close_tabs_are_red` |
| A release on another heading opens the menu | C2, `a_right_click_elsewhere_in_the_header_does_nothing` |
| Losing the focus, or another button, keeps the right press | C2, `a_right_click_elsewhere_in_the_header_does_nothing` |
| A menu opens while a close waits for its answer | C2, `a_right_click_elsewhere_in_the_header_does_nothing` |
| The menu covers the row of the pointer | C3, `a_menu_in_the_strip_is_below_the_pointer_and_on_the_screen` |
| The menu never goes above, or never moves left | C3, `the_box_is_below_its_row_or_above_it`, `a_menu_in_the_pane_is_beside_the_pointer_and_on_the_screen` |
| A right-click does not highlight its row | C4, `a_right_click_in_the_pane_highlights_the_row_first` |
| An unchecked row has a menu | C4, `the_checked_tabs_have_a_menu_of_their_own` |
| A right-click moves the keyboard's row with Multi Select on | C4, `the_checked_tabs_have_a_menu_of_their_own` |
| Shift+F10 works when a button has the focus | C4, `shift_f10_opens_the_menu_below_the_highlighted_row` |
| The key does not yield to an older shortcut | C4, `the_tab_menu_key_yields_to_an_older_dialog_shortcut` |
| The strip never scrolls to the active tab, or always does | C5, `the_command_opens_the_active_tabs_menu_below_its_heading` |
| The menu of a pinned tab without a heading is in the corner | C5, `the_command_opens_below_the_slot_for_a_pinned_tab_without_a_heading` |
| Up does not wrap | C6, `the_keys_choose_an_item` |
| A right-click runs an item | C6, `the_mouse_chooses_an_item` |
| A right-click outside does not close the menu | C6, `a_click_outside_only_closes_the_menu` |
| A click outside also reaches what is there | C6, `a_click_outside_only_closes_the_menu` |
| The second click on an item reaches what the item opened, or the pane | C6, `a_double_click_on_an_item_runs_it_once` |
| The strip moves when a group is collapsed from the menu | C7, `collapsing_from_the_menu_holds_the_strip` |
| The batch does not say which tab to show | C8, `closing_beside_a_tab_that_is_not_active`, `a_menu_close_asks_about_unsaved_tabs` |
| A later close, or any other removal, still shows that tab | C8, `a_batch_shows_its_tab_only_for_its_own_close` |
| That tab is shown although it is hidden | C8, `a_batch_shows_its_tab_only_for_its_own_close` |
| A closed stream does not show that tab | C8, `a_batch_that_closes_a_stream_shows_its_tab` |
| A stopped Close Tabs to the Left or Right highlights the tab that stopped it | C8, `a_stopped_close_returns_to_where_the_menu_was_opened` |
| An error returns to the pane's close button | C8, `a_stopped_close_returns_to_where_the_menu_was_opened` |
| A pane menu does not report the closed tabs, or Close Group does | C8, `a_completed_close_returns_to_the_editor` |
| A changed placement, an empty group or another session keeps the menu | C9, `the_menu_follows_its_target` |
| The pane under the menu does not follow, or the menu stays below a row that is gone | C9, `the_menu_follows_its_target` |
| An item that no longer applies still runs | C9, `a_press_is_dropped_when_the_items_change` |
| A press lasts although the items changed | C9, `a_press_is_dropped_when_the_items_change` |
| The menu lays the document out again, or a dialog does not | Regression, `a_context_menu_does_not_lay_the_document_out_again` |
