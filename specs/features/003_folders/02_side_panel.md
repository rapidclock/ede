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

## Validation record

Pending. The stage is a design draft.
