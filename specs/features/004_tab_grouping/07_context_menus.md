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

None yet.

## Validation record

Pending. The stage is a design draft.
