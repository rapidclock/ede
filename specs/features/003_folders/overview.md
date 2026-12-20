# Folders

Target release `0.3.0`, approved by the user. Project name `folders`, branch
`feat/folders`, based on `main` at `e095149` (`0.2.8`). All seven stages are
implemented and merged into `feat/folders`, and the feature is finalized as
`0.3.0`. Where a later stage changed something written here, the stage's
record governs; the amendments are listed under
[Amendments](#amendments).

## Requirements

Requirements as given by the user, with the decisions agreed during review.

1. **Open a folder.** The existing Open command and picker can open a
   directory as well as a file. `ede DIR` on the command line does the same.
2. **Folder sessions.** Each folder opening creates a new, dedicated session
   named after the directory. Opening a folder that already has an open session
   creates another one, named `src (2)`, `src (3)` and so on. This lets two
   people on one machine work on the same folder without one person's close
   affecting the other. A folder session can be renamed; only its label
   changes.
3. **Side panel.** A folder session shows a directory navigator on the left.
   - Navigation never goes above the opened folder.
   - The panel can be collapsed so that the document uses the full width, as
     today. It can be resized by dragging its edge or with keys.
4. **Folder and file indicators.** Folders show a yellow `>` (collapsed) or
   `v` (expanded) and cyan names. Files show a magenta `-` and plain names.
   No file-type icons. Use the terminal's palette colors so dark and light
   themes both work. Symlinks show an italic name followed by a dim `→`.
5. **Create, rename and delete.** Right-click, or a keyboard equivalent, opens
   a context menu with New File, New Folder, Rename and Delete. The same four
   actions also appear as buttons in the panel, and **Folder Options** can
   hide the buttons.
   - Names are entered inline in the panel.
   - On a folder, New creates inside that folder. On a file, New creates in
     the file's parent folder. On empty panel space, New creates in the root.
   - Delete is permanent after a confirmation. Deleting something with
     unsaved tabs needs an extra confirmation instead of being refused.
   - Names follow Linux and macOS rules.
6. **Symlinks.** Symlinked files and folders can be followed. Folders load one
   level at a time when expanded. Symlink chains resolve at most three hops.
7. **Scratches and outside files.** Scratches work in folder sessions. Save As
   starts in the opened folder and can browse anywhere. Files outside the
   folder open as ordinary tabs and do not appear in the tree. Quit and relaunch
   restore the session as it was, including scratches, outside files, panel
   width, collapse state, Folder Options choices and expanded folders.
8. **No version control integration.**
9. **Close.** Closing a folder session discards its state. Opening the same
   folder again starts fresh. Scratches use the existing close choices:
   **Discard All**, **Save Individually**, **Move All**, or Cancel.
10. **Missing folder.** If a folder session's directory is missing when ede
    starts, the Sessions pane shows the error on that row. Switch is
    unavailable and only Close works. If the folder returns, the session is
    usable again. A missing file in any session keeps today's behavior: the
    tab stays with an error and Retry refresh is available.

11. **Search the session.** Find and Find & Replace offer **Current tab**
    and **Current session**, replacing **All open tabs**. Current session
    means every tab in the session, including scratches and files outside the
    folder, and for a folder session also every file in the folder that is not
    open. Searching across sessions is not supported.

### Out of scope

- Preview tabs that open on a single click (a later improvement).
- Moving items by drag and drop, copy and paste of files, and the system Trash.
- Version control status, file-type icons, and searching across sessions.
- A Settings default for new folder sessions' options.

## Interaction design

### Opening

The Open picker keeps its current behavior: Enter or double-click on a folder
descends into it, and on a file opens the file. A new **Open Folder** button
in Open mode opens the highlighted folder, or the picker's current folder when
the highlight is a file or the list is empty. Typing a folder path in the path
field and pressing Open Folder also works. Follow, Save, Export and remote save
modes do not show the button.

`ede DIR` opens a folder session for `DIR`. A directory together with file
arguments, two directories, stdin input or `--follow` is a usage error reported
before any session is created.

### Session names

The base name is the folder's final path component. The root folder is named
`/`. Control characters are replaced with `�`. If the base name is taken
(ignoring case), is `default`, or matches the reserved `Session N` pattern,
append ` (2)`, ` (3)` and so on until it is valid. The Sessions pane shows the
folder path under a folder session's name, and Tab Details shows it for files
in that session.

### Layout

| Element | Behavior |
| --- | --- |
| Panel | Left of the document, between the two workspace rules. Header row shows the folder name, a **⚙** Folder Options button and a collapse button. An action row below it holds **+File**, **+Dir**, **Ren** and **Del**, acting on the selected row as the context menu does; it wraps or clips like other button rows. Rows below show the tree. |
| Divider | One column, drawn with the same thin style as the workspace rules. Drag it to resize. |
| Width | Starts at the smaller of 30 columns and a quarter of the terminal width. Minimum 12 columns. The document keeps at least half the width. |
| Small terminals | When the document would fall below 20 columns, the panel is hidden for display without changing the saved state. |
| Collapsed | The document uses the full width. A one-column strip with `›` at the left edge reopens the panel by click. |

### Tree

- Folders first, then files, each sorted by name ignoring case, with a
  stable byte-order tie break.
- Indent two columns per level. Names that do not fit end with `…`.
- Single click selects a row. A click on a folder's `>`/`v` toggles it.
  Double-click on a folder toggles it. Double-click on a file opens it, or
  switches to its tab if it is already open in this session.
- The active tab's file is highlighted in the tree when it is visible.
- **Folder Options** holds **Show hidden files** and **Show action buttons**,
  both on by default. Hidden means a name starting with `.`.

### Keyboard

Default bindings, all configurable in Settings. Bindings are recorded in the
stage that introduces them.

| Key | Context | Action |
| --- | --- | --- |
| Ctrl+B | Anywhere in a folder session | Show or collapse the panel. |
| Ctrl+E | Anywhere in a folder session | Move focus to the panel, or back to the document. |
| Up, Down, Home, End, PageUp, PageDown | Panel | Move the selection. |
| Right / Left | Panel | Expand / collapse, or move to the first child / parent. |
| Enter | Panel | Toggle a folder or open a file. |
| Alt+Left / Alt+Right | Panel | Narrow / widen the panel by two columns. |
| Shift+F10 | Panel | Open the context menu for the selected row. |
| Ctrl+R / Delete | Panel | Rename / Delete the selected row. F2 stays the global Actions key (amended in stage 03). |
| Escape | Panel | Return focus to the document. |

### Colors

| Item | Color |
| --- | --- |
| Folder indicator `>` / `v` | Yellow |
| Folder name | Cyan |
| File indicator `-` | Magenta |
| File name | Default foreground |
| Symlink | Italic name, dim `→` after it |
| Unreadable or broken entry | Red indicator, name unchanged, error in the status line when selected |
| Selection | Reverse video |
| **+File**, **+Dir**, context menu New File and New Folder | Green (create role) |
| **Ren**, context menu Rename | Yellow (change role, standard yellow) |
| **Del**, context menu Delete, the delete confirmations' Delete buttons | Red (destructive role) |
| **⚙**, **‹**, `›`, Refresh, Folder Options **Close** | Default foreground (neutral role) |

Button colors follow the role colors established in
[Sessions R2](../002_sessions/06_integrated_live_acceptance.md#r2--button-color-coding),
with the same `[Label]` and focused `>Label<` forms, so color is never the
only cue. Disabled buttons are dim regardless of role. Use the terminal's
16-color palette only, so the user's dark or light theme
supplies the actual shades. Italic is decorative; the `→` marker carries the
meaning where italics are not rendered.

## Implementation research

| Area | Current behavior and consequence |
| --- | --- |
| [Session catalog](../../../src/recovery/catalog.rs) and [codec](../../../src/recovery/catalog/codec.rs) | `EDECAT02` records sessions, tabs and receipts. Readers reject unknown record kinds and trailing bytes, so adding a folder record means `0.2.x` binaries refuse a profile that has a folder session. `0.2.5` accepted the same trade-off for remote rows. Records are capped at 64 KiB, which bounds the saved list of expanded folders. |
| [Sessions pane](../../../src/app/sessions.rs) and [closing](../../../src/editor/shared/closing.rs) | Sessions already have stable IDs, names with uniqueness rules, per-window views, Close with scratch choices, and peer switching to `default`. Folder sessions add a root and panel state; Close is reused unchanged. |
| [Picker](../../../src/picker.rs) and [dialogs](../../../src/app/dialogs.rs) | The picker has Open, Follow, Save, Export and SaveRemote modes and buttons laid out on its rule. Open Folder is a new control in Open mode. |
| [Layout](../../../src/ui.rs) | One content rectangle drives rendering, caret, pointer and search geometry. The panel takes columns from that rectangle so these stay consistent. |
| [Input](../../../src/ingress.rs) and [mouse routing](../../../src/app.rs) | Right-button events are parsed but not routed. Left drag is used for selection and can be reused to drag the divider. |
| [Search](../../../src/editor/search.rs) and [search UI](../../../src/app/search.rs) | Search runs over the in-memory documents of the session's tabs. **All open tabs** already means tabs in the current session. Unopened folder files need a new background file scan that reports matches without opening tabs. |
| [Tab lifecycle](../../../src/editor/session.rs) and [refresh](../../../src/editor/refresh.rs) | Opening an open path focuses its tab. Missing files keep their tab with an error and Retry refresh. Rename and delete reuse this: renaming retargets tabs, deleting leaves tabs in the missing state. |

### Persistence

Add a folder record bound to a session ID: the root path as given (native
bytes, made absolute but not canonicalized), panel width, collapsed flag,
Folder Options choices, and a bounded list of expanded folders as root-relative
paths. Like the session focus, the record is an initial value. Each window
keeps its own panel state while attached and writes it back when it changes,
debounced, and at Quit. The last write wins. Close removes the record with the
session.

## Stages

Implement each authorized stage on a `stage/` branch from `feat/folders` and
open its PR against `feat/folders`. Development versions use prereleases such
as `0.3.0-stage1.dev.1`. Finalize each stage at its version from the table
after final review and explicit human approval, keeping `Cargo.toml` and the
`ede` entry in `Cargo.lock` in sync, and record `ede --version` in the stage's
validation record. Finalize the feature as `0.3.0` on `feat/folders` after a
separate final review and explicit approval, before merging into `main`.

| Stage | Final stage version | Observable outcome | Validation |
| --- | --- | --- | --- |
| [01 — Folder sessions](01_folder_sessions.md) | `0.3.0-stage1` | Open Folder and `ede DIR` create named folder sessions that survive relaunch. A missing folder is reported and can only be closed. | [01 results](01_folder_sessions.md#validation-record) |
| [02 — Side panel](02_side_panel.md) | `0.3.0-stage2` | The panel shows the folder tree in color, opens files by double-click and keyboard, collapses, resizes, offers Show hidden files, and restores after relaunch. | [02 results](02_side_panel.md#validation-record) |
| [03 — Create and rename](03_create_and_rename.md) | `0.3.0-stage3` | Right-click and Shift+F10 open a context menu. New File, New Folder and Rename work inline with validation, and rename retargets open tabs. | [03 results](03_create_and_rename.md#validation-record) |
| [04 — Delete](04_delete.md) | `0.3.0-stage4` | Delete files and folders after confirmation, with an extra confirmation for unsaved tabs. Affected tabs show the missing-file error. | [04 results](04_delete.md#validation-record) |
| [05 — Symlinks and external changes](05_symlinks_and_external_changes.md) | `0.3.0-stage5` | Symlinks display and resolve within the three-hop limit, loops are stopped, and the tree follows outside changes and a disappearing root. | [05 results](05_symlinks_and_external_changes.md#validation-record) |
| [06 — Session search](06_session_search.md) | `0.3.0-stage6` | Find and Find & Replace search the current session, including unopened files in a folder session. Replace All opens affected files as unsaved tabs. | [06 results](06_session_search.md#validation-record) |
| [07 — Integrated live acceptance](07_integrated_live_acceptance.md) | `0.3.0-stage7` | The complete feature passes live checks in macOS Terminal and Ubuntu Ptyxis (UTM) with native mouse and keyboard input. | [07 results](07_integrated_live_acceptance.md#validation-record) |

### Implementer handoff

Read [AGENTS.md](../../../AGENTS.md), this overview, the assigned stage and the
validation records of earlier stages. Start from `feat/folders` after the
preceding stage has merged. Write the focused failing test first, or define a
repeatable manual check where automation is impractical. Each stage lists the
checks that need a live terminal; record them as pending until they run on the
macOS host or the Ubuntu UTM guest.

## Decisions

These follow the agreed direction but were not spelled out in the first
review. All six were implemented as written.

1. A directory mixed with files, two directories, stdin or `--follow` is a
   usage error rather than opening several sessions.
2. Symlinks to folders outside the opened folder are followed (requirement 6).
   The tree never offers a way above its root, but it can show the inside of
   such a target.
3. "Three levels deep" for symlinks means a chain of at most three links.
   A symlinked folder that resolves to itself or one of its displayed
   ancestors is marked as a loop and does not expand.
4. Rename retargets tabs for the renamed path in every session in this profile,
   not only the folder session, so no tab is left pointing at the old path.
5. `0.2.x` binaries refuse a profile that contains a folder session. The user
   is expected not to downgrade after creating one.
6. Session search skips the `.git` folder, binary files and files over 16 MiB,
   and follows **Show hidden files**. Replace All on unopened files opens each
   affected file as a tab with the change unsaved, so it can be reviewed,
   undone and saved; it is refused if those tabs would exceed the session's
   64-tab limit. See [stage 06](06_session_search.md).

## Amendments

Later stages changed these points of the design above. Each stage's
specification and the
[stage 07 decisions](07_integrated_live_acceptance.md#decisions) hold the
detail.

- **Colors.** Folder names and markers no longer use the palette's cyan and
  yellow, which were unreadable on light themes. They use fixed shades from
  the 256-color cube: blue 32 for folder names and orange 166 for folder
  markers, the change role and the session accent.
- **Collapse control.** The header has no collapse button. A two-cell orange
  tab on the divider collapses the panel, and the same tab on the collapsed
  strip reopens it.
- **Gutter.** Two blank columns separate the divider from the document.
- **Missing folder.** A session whose folder is missing can be renamed as
  well as closed; only Switch is unavailable.
- **Rename and Delete keys.** Ctrl+R renames and Delete deletes in the panel;
  F2 stays the global Actions key.
- **Links outside the folder.** New, Rename and Delete act on entries reached
  through a followed link, with a warning that the location is outside the
  opened folder.
- **Session path placement.** The Sessions pane shows a folder session's
  path after its name on the same row, clipped with `…`.
- **Name length.** The name field no longer limits names to 255 bytes; the
  file system decides, and a name or path it finds too long is reported
  under the field (stage 07, *The file system judges length*).
- **Unchanged rename.** A Rename that leaves the shown name as it was renames
  nothing, even when the name has surrounding spaces that trimming would
  remove (stage 07, *Coverage review*).

## Validation record

- Design reviewed against `main` at `e095149` (`0.2.8`).
- Stage results: each stage's validation record, linked from the
  [stage table](#stages). Live checks that stages 01–06 list as pending ran
  in stage 07 on Ubuntu Ptyxis. The hand checks on macOS Terminal.app and
  iTerm2 are deferred by the human, as stage 07 records.
- Final review, CI and the `0.3.0` version:
  [stage 07, final review](07_integrated_live_acceptance.md#final-review-and-030--2026-12-18).
- Coverage review, its defect fixes and new tests:
  [stage 07, coverage review](07_integrated_live_acceptance.md#coverage-review--2026-12-20).
