# Tab grouping

Target release `0.4.0`, approved by the user. Project name `tab_grouping`,
branch `feat/tab-grouping` (the user's spelling), based on `main` at `0956474`
(`0.3.2`). The requirements, the interaction design and the screens below were
agreed with the user through a question round and four mockup rounds on
2026-12-21. The user asked for the overview and the stage breakdown together,
so both are in this draft. Implementation of a stage starts only when the user
authorizes it.

Speeding up the Linux CI job was requested alongside this feature. It is ad
hoc maintenance on `adhoc/parallel-linux-ci`, merged into `feat/tab-grouping`
ahead of the stages, and is not specified here.

## Requirements

Requirements as given by the user, with the decisions agreed during review.

1. **Pinned tabs.** A tab can be pinned. Pinned tabs sit at the left of the
   tab strip and stay there while the other tabs scroll. Pinned is a reserved,
   built-in section: always first, with no name to edit, no color and no
   collapse.
2. **Tab groups.** A group is created by naming it. The name appears in the
   strip as a colored pseudo-tab (a *chip*) that has no content of its own.
   Clicking the chip collapses the group's tabs into it; clicking it again
   expands them, and the active tab stays the same. Each group gets a random
   color. There is no color picker.
3. **One placement.** A tab is pinned, in exactly one group, or neither. A
   grouped tab cannot be pinned and a pinned tab cannot be grouped; the action
   that would do so is not offered.
4. **Per session, shared, persistent.** Pins and groups belong to one session.
   Every window attached to the session sees the same pins and groups, and
   they survive Quit and relaunch. Whether a group is collapsed is each
   window's own choice, saved with the session as the starting value for the
   next window, like the folder panel's state.
5. **Moving between sessions.** An unpinned, ungrouped tab moves as it does
   today. A pinned tab can never move. A grouped tab cannot move by itself. A
   group moves only as a whole, and only from its header row in the Tabs pane.
6. **Tabs pane.** The pane is redesigned around one unambiguous target. A
   **Multi Select** switch chooses between acting on the one highlighted row
   and acting on checked rows. Pinned tabs and groups are listed first as
   trees, then the ungrouped tabs. Everything the pane does today stays
   possible, and it gains Pin, Unpin, Add to Group, Ungroup and the group
   actions Rename Group, Ungroup All, Move to Session and Close Group. The pane
   is as high as its list needs, from 20 rows up to the window's height.
7. **Context menu.** Right-click on a tab offers Pin or Unpin, Add to Group or
   Remove from Group, Close Tab, and Close Tabs to the Left and to the Right.
   A group chip has its own menu. Adding to a group opens a dialog that
   chooses an existing group or names a new one.
8. **Hidden, not dimmed.** An action that does not apply to its target is left
   out of menus and button rows instead of being shown disabled.
9. **Tab limit.** A session holds up to 150 tabs, up from 64. Chips do not
   count, and there is no separate limit on groups.

## Out of scope

- Reordering tabs or groups by dragging or by command.
- Choosing or changing a group's color.
- Nested groups, and groups or pins that span sessions.
- Pinning or grouping a private saved-version comparison tab. It has no
  shared row, so it stays an ordinary tab of its window.
- A `0.3.x` binary reading a profile that uses the new features
  ([decisions 1 and 21](#decisions)).

## Terms

- **Placement.** Where a tab sits: *pinned*, *in group G*, or *ungrouped*.
- **Section.** The pinned tabs, the tabs of one group, or the ungrouped tabs.
- **Display order.** Pinned tabs, then each group in creation order with its
  tabs, then the ungrouped tabs. Within a section tabs keep the order they
  joined it. The strip, the Tabs pane, Previous and Next tab, Close Tabs to
  the Left and Right, and search across tabs all use this one order.
- **Visible tab.** A tab that is not inside a collapsed group of this window.
  Pinned and ungrouped tabs are always visible.
- **Chip.** A group's pseudo-tab in the strip.

## Interaction design

### Rules of placement

- Pin and Add to Group put the tab at the end of that section. Unpin and
  Ungroup put it first among the ungrouped tabs. Several tabs handled at once
  keep their relative order.
- A new tab, a tab moved in from another session and a scratch restored from
  Recovery arrive ungrouped at the end. (A restored scratch returns to its
  old position today.)
- A group exists only while it has tabs. When its last tab leaves or closes,
  the group is deleted.
- Group names are trimmed, 1 to 24 terminal cells and at most 96 bytes,
  without control characters, and unique in the session ignoring case.
  `Pinned` is reserved.
- A new group's color is drawn at random from the eight group colors not yet
  used in the session. When all eight are used, it is drawn from the colors
  used least often.
- Stdin, follower and remote tabs can be pinned or grouped. Stdin and
  follower tabs are still not restored after a restart. A group that holds a
  live stream cannot move to another session, because the stream cannot.
- A tab without a shared row (a private saved-version comparison, or a tab
  still being admitted) cannot be pinned or grouped and is shown with the
  ungrouped tabs.
- A window with no attached session, as while it switches to `default` after
  its session was closed, offers no pins or groups.

### Collapse and expand

- Collapsing a group hides its tab headings in this window only. The chip
  then shows the number of tabs.
- The active tab is never inside a collapsed group. Collapsing the group that
  holds it switches to the next visible tab after the group, or else the
  nearest visible tab before it. If no tab is visible, the window shows the
  empty-session screen with **Open File** (Ctrl+O) and **New Scratch**
  (Ctrl+N), and no error.
- Expanding a group shows its headings beside the chip and leaves the active
  tab as it is. Only while no tab is shown does it bring up the group's first
  tab.
- A request for one particular tab (Tabs pane, folder panel, Open of a file
  that is already open, a search result, a prompt that must show the tab)
  expands its group first.
- Previous and Next tab (F7, F8) walk the visible tabs in display order and
  wrap.
- When the shown tab goes away (closed, moved, closed by another window),
  the replacement is chosen among visible tabs by today's rule for that
  case, and no group is expanded for it. With no visible tab the window
  shows the empty-session screen, and shows the first visible tab as soon as
  one exists. [Stage 04](04_tab_strip.md#which-tab-is-shown) lists every
  path.

### Tab strip

```text
│▪main.rs│▪lib.rs║    │ Docs ▸ │README.md ×│notes.txt ×│ Build ▸ │Cargo.toml ×│     6›│ [Session 1] [Tabs] [Menu] [Quit]
───────────────────────━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━─────────────────────────────────────────
```

```text
│▪main.rs│▪lib.rs║    │ Docs ▸ │README.md ×│notes.txt ×│ Build 3 ▾ │app.rs ×│       3›│ [Session 1] [Tabs] [Menu] [Quit]
───────────────────────━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━────────────────────────────────────────────────────
```

```text
│▪main.rs│▪lib.rs║  ‹3│build.rs ×│ci.yml ×│app.rs ×│ui.rs ×│config.toml ×│todo.md ×│  │ [Session 1] [Tabs] [Menu] [Quit]
```

```text
│▪main…│▪lib.…│▪app…│▪ui.…│▪con…│▪tod…│▪+2║ Docs 2 ▾ │NOTES.md ×│                     │ [Session 1] [Tabs] [Menu] [Quit]
```

- **Pinned area.** A pinned heading is `▪` (blue 32) and the tab's markers
  and name, at most 12 cells in all, with no `×`. Ctrl+W, the context menu and the
  Tabs pane still close a pinned tab. `║` ends the pinned area. The area never
  scrolls and never takes more than half of the strip, dividers included:
  names shrink evenly to 4 cells, and then a last slot `▪+N` stands for the
  pinned tabs that do not fit and opens the Tabs pane. The active pinned tab
  is always among the headings shown.
- **Scrolling area.** Chips and unpinned headings scroll together, right of
  `║`. While tabs are hidden, the `‹N` slot follows `║`. Counts have room
  for three digits.
- **Chip.** ` Docs ▸ ` when expanded and ` Docs 3 ▾ ` when collapsed, bold
  black on the group's color. `▸` says the tabs are laid out to the right;
  `▾` says they are folded in. A click toggles the group.
- **Group rule.** The rule under the strip is drawn heavy (`━`) in the
  group's color under the chip and its shown headings.
- The active heading stays bold reverse video, pinned or not.

When every tab is inside a collapsed group:

```text
│ Build 3 ▾ │                                                                         │ [Session 1] [Tabs] [Menu] [Quit]
─━━━━━━━━━━━━───────────────────────────────────────────────────────────────────────────────────────────────────────────
   Open File (Ctrl+O)
   New Scratch (Ctrl+N)
```

The eight group colors are fixed shades of the 256-color cube, chosen to stay
readable under bold black text on dark and light themes: 69, 178, 71, 167,
175, 140, 80 and 209. Stage 08 may adjust a shade after live checks.

### Tabs pane

Multi Select off, the default. One highlighted row is the target and the
bottom border names it. There are no checkboxes and no `>` marker; the active
tab is tagged `· active`.

```text
┌ Tabs — Enter or double-click switches ───────────────────────────────┐
│[Multi Select: Off]                                            11 tabs│
│                                                                      │
│ ▪ Pinned · 2 tabs                                                    │
│   ├─ main.rs · active                                                │
│   └─ lib.rs                                                          │
│                                                                      │
│  Docs  · 2 tabs                                                      │
│   ├─ README.md                                                       │
│   └─ notes.txt                                                       │
│                                                                      │
│  Build  · 3 tabs · collapsed                                         │
│   ├─ Cargo.toml                                                      │
│   ├─ build.rs                                                        │
│   └─ ci.yml                                                          │
│                                                                      │
│ app.rs                                                               │
│ ui.rs                                                                │
│ config.toml                                                          │
│ todo.md                                                              │
│                                                                      │
│[Back]        [Details] [Pin] [Add to Group] [Move to Session] [Close]│
└ Selected: app.rs ────────────────────────────────────────────────────┘
```

The button row depends on the highlighted row:

| Highlighted row | Buttons |
| --- | --- |
| Ungrouped tab | `[Details] [Pin] [Add to Group] [Move to Session] [Close]` |
| Grouped tab | `[Details] [Add to Group] [Ungroup] [Close]` |
| Pinned tab | `[Details] [Unpin] [Close]` |
| Group row | `[Rename Group] [Ungroup All] [Move to Session] [Close Group]` |
| Pinned row | `[Unpin All] [Close Pinned]` |

Multi Select on. Checkboxes appear, the highlight bar goes away, and the
buttons act on the checked tabs only. Until a box is checked there are no
action buttons.

```text
┌ Tabs — Space or click checks a tab ──────────────────────────────────┐
│[Multi Select: On] [Select All] [Clear Selection]              11 tabs│
│                                                                      │
│[ ]  ▪ Pinned · 2 tabs                                                │
│[ ]    ├─ main.rs · active                                            │
│[ ]    └─ lib.rs                                                      │
│                                                                      │
│[ ]   Docs  · 2 tabs                                                  │
│[ ]    ├─ README.md                                                   │
│[ ]    └─ notes.txt                                                   │
│                                                                      │
│[ ]   Build  · 3 tabs · collapsed                                     │
│[ ]    ├─ Cargo.toml                                                  │
│[ ]    ├─ build.rs                                                    │
│[ ]    └─ ci.yml                                                      │
│                                                                      │
│[x]  app.rs                                                           │
│[x]  ui.rs                                                            │
│[ ]  config.toml                                                      │
│[x]  todo.md                                                          │
│                                                                      │
│[Back]                [Pin] [Add to Group] [Move to Session] [Close 3]│
└ Selected: 3 tabs ────────────────────────────────────────────────────┘
```

[Stage 05](05_tabs_pane.md) holds the full rules.

### Context menus

| Target | Items |
| --- | --- |
| Ungrouped tab | Pin Tab · Add to Group… · Close Tab · Close Tabs to the Left · Close Tabs to the Right |
| Grouped tab | Add to Another Group… · Remove from Group · Close Tab · Close Tabs to the Left · Close Tabs to the Right |
| Pinned tab | Unpin Tab · Close Tab |
| Group chip | Collapse Group or Expand Group · Rename Group… · Ungroup All · Close Group |

Close Tabs to the Left and to the Right close only tabs of the target's own
section: the other tabs of its group for a grouped tab, shown or collapsed,
and the other ungrouped tabs for an ungrouped tab. They are not offered on a
pinned tab, never close a pinned tab, and run the normal close checks. An
item with nothing to close is hidden. In the Tabs pane the group row's menu has the pane's group actions,
and with Multi Select on the menu lists the actions for the checked tabs.
[Stage 07](07_context_menus.md) holds the full rules.

### Group dialogs

```text
┌ Add 2 tabs to a group ───────────────────────────────┐
│                                                      │
│    Docs                                      2 tabs  │
│    Build                                     3 tabs  │
│ > + New Group                                        │
│                                                      │
│ Name [Research______________________]                │
│      Gets a random color:  Research                  │
│                                                      │
│[Cancel]                                  [Add Here]  │
│                                                      │
└ Enter to add · Esc to cancel ────────────────────────┘
```

```text
┌ Rename group ────────────────────────────────┐
│                                              │
│ Name [Documentation________________]         │
│                                              │
│[Cancel]                                [OK]  │
│                                              │
└──────────────────────────────────────────────┘
```

A name that is taken is reported under the field: `A group named Docs
already exists.`

### Commands

New commands appear under **Menu → Tabs** and can be bound in the keybindings
table. None has a default key except the context menu inside the Tabs pane.

| Command | Label | Default key |
| --- | --- | --- |
| `toggle_pin_tab` | Pin / Unpin Tab | none |
| `add_tab_to_group` | Add Tab to Group | none |
| `remove_tab_from_group` | Remove Tab from Group | none |
| `collapse_tab_group` | Collapse Tab Group | none |
| `close_tabs_to_left` | Close Tabs to the Left | none |
| `close_tabs_to_right` | Close Tabs to the Right | none |
| `tab_context_menu` | Tab Context Menu | Shift+F10 in the Tabs pane |

They act on the active tab. The Actions menu is a fixed list, so a command
that does not apply reports why in the status row instead of being hidden.

## Implementation research

| Area | Current behavior and consequence |
| --- | --- |
| [Session catalog](../../../src/recovery/catalog.rs) and [codec](../../../src/recovery/catalog/codec.rs) | `EDECAT02` holds session, tab and receipt records. A tab row has `id`, `session`, `order`, `membership`, `kind` and a saved view; nothing says where it sits beyond `order`. Readers reject unknown record kinds and trailing bytes, and new features have so far been added as new record kinds written only when used (folder sessions, remote rows), so older binaries still read profiles that do not use them. Placement and groups follow the same pattern. Records are capped at 64 KiB. |
| [Catalog audit](../../../src/recovery/catalog/audit.rs) | Runs on every read and before every publication, in batches of records. Rejects a session with more than `TAB_LIMIT` ordinary tabs, a duplicate `order` within a session (retained Recovery rows included), and dangling or duplicate references. The limit rises, and the audit gains the group invariants. A `0.3.x` binary, including one still running, refuses a catalog with more than 64 tabs in a session or with the new record kinds. |
| [Registry transactions](../../../src/recovery/catalog/registry.rs), [tabs](../../../src/recovery/catalog/registry/tabs.rs), [movement](../../../src/recovery/catalog/registry/movement.rs), [closing](../../../src/recovery/catalog/registry/closing.rs) | Every change is one atomic catalog publication under the registry lock. A tab is addressed by `TabAuthority` (`id`, `session`, `membership`). New tabs and moved tabs take `order = max + 1`; nothing reorders tabs today. Move checks capacity, duplicate paths and live streams and is all or nothing. Close Session's **Move All** moves scratches to another session. Placement changes are new transactions; every transaction that removes a tab must also delete a group it empties. |
| [Window reconcile](../../../src/editor/shared.rs) | `reconcile_shared` sorts the window's tabs by the catalog `order` it has cached, and `reconcile_existing` refreshes a cached row only when `membership` or scratch content changed (a rename is special-cased). A change of `order` or placement alone is ignored today. Placement changes must not change `membership`, because that would invalidate other windows' authority and reload their tabs; reconcile needs a path that adopts order and placement in place. |
| [Tab lifecycle](../../../src/editor/session.rs) and [departures](../../../src/editor/shared/movement.rs) | `admit_tab` enforces the tab limit per session and charges 128 KiB of the 32 MiB buffer pool per tab; a window keeps the tabs of every session it has visited. `cycle_tab`, `remove_tab`, `park_departing`, the attach fallback, `show_first_arrival` and startup each choose a tab from the tab list. Private comparison tabs (`comparison_of`) and tabs still being admitted have no catalog row and keep their index when shared rows are sorted. Every chooser must use visible tabs in display order. |
| [Limits](../../../src/lib.rs) | `TAB_LIMIT = 64` is used for startup arguments, admission, movement, closing, search and recovery, and the text `64 open tabs` is written out in several messages. `provide_descriptor_headroom` raises the soft descriptor limit to at most 1024; a tab needs four descriptors, so 150 tabs need 600 before snapshots, I/O and workers. At 150 tabs the per-tab charge is 18.75 MiB of the 32 MiB pool. Both costs are per window over every session it has visited: three full sessions are 192 tabs today and 450 at the new limit. The legacy migration's overflow threshold also follows `TAB_LIMIT`. |
| [Layout and strip](../../../src/ui.rs) | `add_tab_strip` lays out headings with a `×`, shrinks labels from 30 to 16 cells, then shows a window of tabs with counted arrows. The arrow slot assumes two digits. The Tabs pane is an overlay capped at 72×20 by `overlay_rect(76, 22)`. Its rows carry `>` for the active tab, a highlight bar and a checkbox. |
| [Tabs pane commands and batch close](../../../src/app/dialogs.rs) (`close_tabs`; `advance_tab_close` in [app.rs](../../../src/app.rs)), [move](../../../src/app/sessions.rs) | Marks live in `marked_tabs`; Close and Move act on the marks, or on the highlighted row when nothing is marked. A completed close or move leaves the pane for the editor; a cancelled or failed close returns to the pane with the marks kept. The wheel moves the highlight three rows. `select_row` and `close_selected_tab` are bindable in the pane. These flows are reused; only the way the target is chosen changes. |
| [Folder context menu](../../../src/app/folder.rs), [input](../../../src/ingress.rs), [keys](../../../src/settings/keys.rs) | Right-click is parsed and routed for the folder panel, which opens a menu at the pointer; Shift+F10 opens it from the keyboard. The tab menus reuse that routing and rendering, but hide inapplicable items where the folder menu dims them. The window holds one modal at a time, so a menu over the Tabs pane needs the pane kept and drawn beneath it. |
| [Commands](../../../src/command.rs) and [Actions menu](../../../src/app/menu.rs) | Commands have a stable name, a label and one default binding table. **Menu → Tabs** lists Tabs, Close tab and Tab details. A README unit test checks the keymap table. |

### Persistence

Two new record kinds, written only when needed:

- A **group** record: group ID, session ID, creation generation, name, color
  index and the saved collapsed flag.
- A **placed tab** record: a tab record plus its placement, pinned or a group
  ID. An ungrouped tab keeps today's tab record.

A profile with no pinned tab and no group is therefore byte-for-byte what
`0.3.2` writes, apart from the tab limit. The collapsed flag is an initial
value: each window keeps its own state for the sessions it visits and writes
it back, debounced, when it leaves the session and at Quit, and the last
write wins. Placement changes leave
`membership` revisions alone. [Stage 02](02_placement_model.md) holds the
format and the transactions.

## Stages

Implement each authorized stage on its `stage/` branch from
`feat/tab-grouping` and open its PR against `feat/tab-grouping`. A stage
branch may use prereleases of its stage version while it iterates. Each
stage merges at the version in the table, squashed, with `Cargo.toml` and the
`ede` entry in `Cargo.lock` in sync, and records `ede --version` in its
validation record. Finalize the feature as `0.4.0` on `feat/tab-grouping`
after the final review and explicit approval. The user merges
`feat/tab-grouping` into `main`.

| Stage | Stage version | Observable outcome | Validation |
| --- | --- | --- | --- |
| [01 — Tab limit](01_tab_limit.md) | `0.4.0-dev.1` | A session opens 150 tabs. Startup, messages, strip counters, descriptors and memory are sized for it. | [01 results](01_tab_limit.md#validation-record) |
| [02 — Placement model](02_placement_model.md) | `0.4.0-dev.2` | Pins and groups are shared, persisted session state. **Pin / Unpin Tab** works from the Actions menu, and every window orders its tabs pinned, groups, ungrouped. | [02 results](02_placement_model.md#validation-record) |
| [03 — Group chooser and tab commands](03_group_chooser_and_commands.md) | `0.4.0-dev.3` | Add Tab to Group opens the chooser and creates or joins a group. Remove Tab from Group and Close Tabs to the Left and Right work from the Actions menu. | [03 results](03_group_chooser_and_commands.md#validation-record) |
| [04 — Tab strip](04_tab_strip.md) | `0.4.0-dev.4` | The strip shows the pinned area and colored chips. Chips collapse and expand, and navigation follows visible tabs. | [04 results](04_tab_strip.md#validation-record) |
| [05 — Tabs pane](05_tabs_pane.md) | `0.4.0-dev.5` | The redesigned pane: Multi Select switch, trees, per-row buttons, group rename, a height that follows the list. | [05 results](05_tabs_pane.md#validation-record) |
| [06 — Group move](06_group_move.md) | `0.4.0-dev.6` | A whole group moves to another session from its row in the Tabs pane. | [06 results](06_group_move.md#validation-record) |
| [07 — Context menus](07_context_menus.md) | `0.4.0-dev.7` | Right-click and Shift+F10 open the tab and chip menus in the strip and the Tabs pane. | [07 results](07_context_menus.md#validation-record) |
| [08 — Integrated live acceptance](08_integrated_live_acceptance.md) | `0.4.0-dev.8`, later corrections `0.4.0-dev.10`, then `0.4.0` | The complete feature passes live checks in real terminals, across windows and across versions, and the README describes it. | [08 results](08_integrated_live_acceptance.md#validation-record) |
| [09 — Status notices](09_status_notices.md) | `0.4.0-dev.9` | What the window writes to the status row stays there until the next key or click. A defect fix that the user added to the release; it is not part of tab grouping. | [09 results](09_status_notices.md#validation-record) |

### Implementer handoff

Read [AGENTS.md](../../../AGENTS.md), this overview, the assigned stage and the
validation records and handoff notes of earlier stages. Start from
`feat/tab-grouping` after the preceding stage has merged. Write the focused
failing test first, or define a repeatable manual check where automation is
impractical. Each stage lists the checks that need a live terminal; record
them as pending until they run. Keep the README current with each stage's
user-visible behavior, without references to these specifications. A stage's
requirements are not reduced to fit the implementation: when something cannot
be built as written, stop and ask.

## Decisions

Points 1 to 12 were approved by the user before the specification was
written. Points 13 to 32 were added while writing and reviewing it, to close
gaps, and the user approved them on 2026-12-21, together with keeping the
limit at 150 tabs. Point 33 is the user's own rule of the same day. Point 34
came up in stage 04. Points 35 and 36 are changes that the user asked for on
2026-12-23, after using the finished feature.

1. `0.3.x` binaries refuse a profile in which a session has a pinned tab or
   a group. They report the catalog as invalid and leave the data in place.
   The user is expected not to downgrade after using those features.
2. Pinned is a reserved built-in section, not a user group.
3. Strip and pane order is pinned, groups in creation order, ungrouped.
4. Pins and groups are shared by all windows of a session; collapsed state is
   per window.
5. Colors are assigned at random, never chosen.
6. Collapsing the group that holds the only visible tab shows the
   empty-session screen without an error.
7. Inapplicable actions are hidden. With a mixed selection in Multi Select,
   **Move to Session** stays and refuses with `Unpin or ungroup N tabs to
   move`; when no checked tab can move, it is hidden.
8. A group moves only as a whole and only from its header row. Pinned tabs
   never move. Close Session's **Move All** still moves every scratch; the
   moved scratches arrive ungrouped.
9. The tab limit is 150 per session.
10. The Tabs pane has no Switch button; Enter or a double-click switches.
    It has no collapse or expand control.
11. The Tabs pane grows to the window's height; its width stays 72 cells.
    Point 36 says when it grows.
12. Stage PRs are squash-merged into `feat/tab-grouping` and their branches
    deleted.
13. `collapse_tab_group` exists so the keyboard can collapse the
    active tab's group. Expanding from the keyboard is done by opening one of
    its tabs in the Tabs pane. Without it, collapsing would need a mouse.
14. A moved group keeps its name, or becomes `Name (2)`,
    `Name (3)` and so on when the destination has that name; it keeps its
    color unless the destination uses it, then draws a new one; the move is
    all or nothing under the existing move checks.
15. The group name `Pinned` is reserved, in any letter case.
16. With Multi Select on, the context menu in the Tabs pane opens
    only from a checked row (or Shift+F10) and lists the same actions as the
    button row, for the checked tabs. A menu for one row would bring back
    the two-targets confusion the switch removes.
17. After Pin, Unpin, Add to Group or Ungroup in Multi Select,
    the boxes stay checked, so the opposite action is one click away.
18. Close Group, Close Pinned and Close Tabs to the Left or Right
    ask nothing beyond the normal unsaved-changes prompts, like Close on
    several checked tabs today.
19. The strip's arrow counts say how many tabs are hidden on that
    side, counting the tabs of a hidden collapsed chip.
20. A collapsed chip shows `!` when one of its tabs needs
    attention and `*` when one is modified, so folding a group never hides
    that a tab needs the user.
21. The 150-tab limit has the same consequence as decision 1: a
    `0.3.x` binary refuses a profile in which a session has more than 64
    tabs. A `0.3.x` window that is still running when `0.4.0` first writes a
    pin, a group or a 65th tab stops saving session changes until it is
    restarted with the new version; the README tells the user to quit older
    windows first.
22. The Actions menu is a fixed list, so the new commands stay
    listed there and report why they do not apply. Hiding applies to context
    menus and button rows.
23. Private saved-version comparison tabs cannot be pinned or
    grouped.
24. Details of the strip that the mockups did not settle: when
    not even one pinned heading fits in half the strip, the pinned area is a
    single `▪N` slot; chip names shrink to 8 cells before tabs are hidden;
    once all eight colors are used, a new group takes one of the least-used
    colors.
25. After collapsing the active tab's group, the window shows
    the next visible tab after the group, or else the nearest one before it.
26. As today, a completed Close or Move started from the Tabs
    pane returns to the editor, and only a cancelled or failed one returns
    to the pane. Pin, Unpin, Add to Group, Ungroup and Rename Group keep the
    pane open.
27. The pane's top row shows the session's tab count at its
    right end, replacing the `N of M marked` total in today's border.
28. A scratch restored from Recovery arrives last among the
    ungrouped tabs. Today it returns to its old position.
29. A window attaching to a session shows the session's focus
    tab and expands its group, even when the group was saved as collapsed.
30. A moved group arrives as the last group of the destination,
    expanded.
31. For Close Tabs to the Left and Right, private saved-version comparison
    tabs count as ungrouped tabs, as targets and in the range.
32. Close Session's Move All delivers the scratches in display
    order (pinned, groups, ungrouped) rather than in raw catalog order, and
    a session's replacement focus tab after a move is its first tab in
    display order.
33. Close Tabs to the Left and Right act only within the section of the tab
    they are used on: inside a group they close only that group's tabs, and
    on an ungrouped tab only ungrouped tabs. They do not apply to a pinned
    tab; several pinned tabs are closed with Multi Select or Close Pinned in
    the Tabs pane. The commands in the Actions menu follow the same rule as
    the context menus.
34. In a strip too narrow for a chip, its first heading and both arrows side
    by side, the arrows stay and the chip and the heading scroll one after the
    other ([stage 04](04_tab_strip.md#very-narrow-strips)). Chosen by the user
    on 2026-12-22.
35. Expanding a group, from its chip or its menu, only brings up the group's
    tabs. The active tab and its content stay as they are. Before, the group's
    first tab became active each time. It still does while no tab is shown, so
    that the window does not stay empty
    ([stage 04](04_tab_strip.md#collapse-and-expand)).
36. The Tabs pane is as high as its list needs, but at least 20 rows. Its
    greatest height is the window's less 2, which it always had before
    ([stage 05](05_tabs_pane.md#frame)).

## Amendments

- Decision 21, stage 08: a `0.3.x` window that is still running when the
  profile gets a pin, a group or a 65th tab saves nothing at all until that is
  undone, neither its session nor a file through **Save** or **Save As**
  ([stage 08](08_integrated_live_acceptance.md#decisions)). The README says
  so.

## Validation record

- Design reviewed against `main` at `0956474` (`0.3.2`).
- Specification review, 2026-12-21: a first independent review found no
  blocker, 11 major and 9 minor gaps, all addressed. A second independent
  pass confirmed the fixes, verified the mockup arithmetic and the order
  rule, and raised 1 major and 13 minor points, all addressed in this
  revision.
- Approval, 2026-12-21: the user approved decisions 13 to 32 and the
  150-tab limit after reading the specification.
- Trial, 2026-12-23: the user tried the finished feature, approved `0.4.0` and
  asked for decisions 35 and 36.
- Stage results: each stage's validation record, linked from the
  [stage table](#stages). Stages 01 to 09 are merged, each after independent
  review. [Stage 08](08_integrated_live_acceptance.md#validation-record) has
  the live checks of the whole feature, the trace of every requirement, and
  what later reviews of the whole feature found.
