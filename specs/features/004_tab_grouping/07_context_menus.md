# 07 — Context menus

Stage version `0.4.0-dev.7`. Base `feat/tab-grouping` with stages 01–06
merged. Implementation branch `stage/tab_menus` when authorized.

## Outcome

Right-click on a tab heading or a group chip in the strip, or on a row of the
Tabs pane, opens a menu of the actions that apply to it. Shift+F10 opens the
same menu for the highlighted row in the Tabs pane, and the command
`tab_context_menu` opens it for the active tab. Every action already exists
from earlier stages; this stage adds the menus and lets the actions take a
target other than the active tab.

## Menus

Items appear in this order. An item that does not apply is left out; nothing
is dimmed.

| Target | Items |
| --- | --- |
| Ungrouped tab | Pin Tab · Add to Group… · Close Tab · Close Tabs to the Left · Close Tabs to the Right |
| Grouped tab | Add to Another Group… · Remove from Group · Close Tab · Close Tabs to the Left · Close Tabs to the Right |
| Pinned tab | Unpin Tab · Close Tab · Close Tabs to the Right |
| Private comparison tab | Close Tab · Close Tabs to the Left · Close Tabs to the Right |
| Group chip in the strip | Collapse Group or Expand Group · Rename Group… · Ungroup All · Close Group |
| Group row in the Tabs pane | Rename Group… · Ungroup All · Move to Session… · Close Group |
| Pinned row in the Tabs pane | Unpin All · Close Pinned |

- **Close Tabs to the Left** and **to the Right** are left out when that side
  has nothing to close
  ([stage 03](03_group_chooser_and_commands.md#close-tabs-to-the-left-and-right)).
- Without a session, Pin Tab, Add to Group… and Move to Session… are left
  out.
- The menu is drawn like the folder panel's menu: a bordered box, the
  highlighted item in reverse video, Close items in the red close role.

```text
│▪main.rs│▪lib.rs║   │ Docs ▸ │README.md ×│notes.txt ×│ Build ▸ │Cargo.toml ×│      6›│ [Session 1] [Tabs] [Menu] [Quit]
──────────────────────━━━━━━━━━┌─────────────────────────┐━━━━━━━━━━━━━━━━━━━━──────────────────────────────────────────
  1 // main.rs                 │ Add to Another Group…   │
  2                            │ Remove from Group       │
  3                            │ Close Tab               │
  4                            │ Close Tabs to the Left  │
  5                            │ Close Tabs to the Right │
  6                            └─────────────────────────┘
```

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
- **Multi Select on.** No context menu, by pointer or key
  ([overview decision 16](overview.md#decisions)).
- **Editor.** `tab_context_menu`, label **Tab Context Menu**, is in **Menu →
  Tabs** with no default key outside dialogs. It opens the active tab's menu
  below its heading, or below the `▪+N` slot when the heading is not shown.
  With no tab shown it does nothing.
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
| Close Tab | The single-tab close that the heading's `×` runs today, for that tab, with its unsaved-changes prompt. |
| Close Tabs to the Left, to the Right | [Stage 03](03_group_chooser_and_commands.md#close-tabs-to-the-left-and-right) with the menu's tab as the target. From the strip it returns to the editor, from the pane to the pane. |
| Collapse Group, Expand Group | The chip click of [stage 04](04_tab_strip.md#collapse-and-expand). |
| Rename Group… | The [rename dialog](05_tabs_pane.md#rename-group), returning to the opener. |
| Ungroup All, Unpin All | As the pane's buttons. |
| Close Group, Close Pinned | The batch close of the section's tabs, returning to the opener. |
| Move to Session… | The [group move](06_group_move.md) from the pane. |

## Acceptance and checks

| Check | Criterion |
| --- | --- |
| C1 | The item list for every target in the table, with and without a session, and with each side of Close Tabs to the Left and Right empty in turn. No dimmed item exists. |
| C2 | Strip right-click: opens on pinned headings, unpinned headings, `×` and chips; does not switch, close or toggle; does nothing on arrows, slot, empty space and header buttons; a press and release on different targets does nothing. |
| C3 | Placement at the pointer and fitted at the right and bottom edges, at 120, 60 and 40 columns. |
| C4 | Pane: right-click highlights the row first; Shift+F10 opens below the highlighted row; neither opens anything with Multi Select on or on blank rows; Shift+F10 in another dialog does nothing. |
| C5 | `tab_context_menu` from the Actions menu and a user binding opens the active tab's menu below its heading, below the slot for a pinned tab behind `▪+N`, and nothing with no tab shown. |
| C6 | Keyboard and mouse use: wrap, Enter, click, Escape, outside click, outside right-click. |
| C7 | Each item runs on the menu's target while a different tab is active, and the active tab stays unless it is closed or its group collapses. |
| C8 | Return paths: chooser, rename and batch close opened from a strip menu return to the editor; opened from a pane menu they return to the pane with the row highlighted. |
| C9 | The menu closes when its target is closed, pinned or grouped by another window. |
| C10 | The folder panel's context menu and Shift+F10 there are unchanged. |
| C11 | PTY: right-click a heading, pin it from the menu; right-click a chip, collapse it; Shift+F10 in the Tabs pane, remove a tab from its group. |
| Regression | `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`. The README keymap-table test passes with `tab_context_menu`. |

Live checks pending for stage 08: right-click delivery on headings and chips
with mouse reporting on in macOS Terminal, iTerm2 (which keeps right-clicks
unless configured) and Ubuntu Ptyxis; Shift+F10 delivery in the Tabs pane.

## Implementation notes and amendments

None yet.

## Validation record

Pending. The stage is a design draft.
