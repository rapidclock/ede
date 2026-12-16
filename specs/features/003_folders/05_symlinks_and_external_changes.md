# 05 — Symlinks and external changes

Final stage version `0.3.0-stage5`. Base `feat/folders` with stages 01–04
merged. Implemented on `claude/project-thread-8dbfir` (PR against
`feat/folders`).

## Outcome

Symlinked files and folders are marked in the tree and can be followed.
Folders still load one level at a time. Link chains longer than three hops
and folder loops are stopped with a clear marker. The tree follows changes
made outside ede, and a root that disappears while ede runs is reported
without losing open tabs.

## Symlink display

- A symlink's name is italic and followed by a dim ` →`. The indicator and
  name color are those of the target's kind (folder or file).
- A broken link, a link that exceeds the hop limit, or one whose target cannot
  be read shows a red `-` indicator, since its kind is unknown, and the reason in the status line when selected, for example
  `Broken link to ../missing.txt`.
- Tab Details for a file opened through a link shows both the link path and
  the resolved path.

## Following links

- Resolve a link by following at most three links in a chain
  (`a → b → c → target`). A fourth link stops with `Too many links`.
- A symlinked folder expands one level when the user expands it, like any
  folder. Its children may themselves be links and follow the same rule.
- Loop guard: a symlinked folder whose resolved device and inode equal those
  of the root or of any folder above it in the displayed path is marked
  `loop` in dim text and does not expand.
- Targets outside the root are allowed. The panel never offers a way above
  the root, and the root is never replaced by a link's target.
- Opening a file through a link opens the link path, as the existing open does
  for links. Save follows the existing symlink-preserving save behavior.

## External changes

- An expanded folder is re-listed when it is expanded again, on the
  **Refresh** command (`refresh_folder_panel`, also in the Folder Options pane
  and in the context menu as **Refresh**), and by polling.
- Polling checks the directory metadata (modified time and inode) of every
  expanded folder that is visible or was visible in the last minute, at most
  once every two seconds per folder, and re-lists only changed folders. Poll
  work runs off the input thread and is bounded to 200 folders per cycle.
- On re-list, keep the selection on the same name if it still exists,
  otherwise on the nearest surviving row. Keep scroll position stable for rows
  above the selection. An entry being renamed or created inline stays put; if
  its folder vanished, the field is cancelled with a message.
- An expanded folder that disappeared collapses and is removed from the tree.

## Root disappears while running

- If the root becomes missing or unlistable, replace the tree with a red
  message, `Folder not found: PATH`, and a **Retry** button. Panel commands
  other than collapse, resize and Folder Options are unavailable.
- Open tabs, scratches and editing are unaffected. Tabs whose files are gone
  behave as missing files.
- When the root comes back, Retry or the next poll restores the tree with the
  saved expanded set.
- The Sessions pane mark from [stage 01](01_folder_sessions.md#sessions-pane)
  applies to other windows and at the next launch.

## Acceptance and checks

- **L1.** Links to a file, a folder inside the root, a folder outside the
  root, a broken link, a three-hop and a four-hop chain. Display, opening,
  Tab Details, and saving through a link.
- **L2.** A folder link to the root, to its parent and to a sibling. The loop
  marker appears only for the ancestor cases and nothing hangs.
- **L3.** Create, delete and rename entries from a shell while the folder is
  expanded and visible, hidden, and collapsed. Polling picks up visible
  changes within a few seconds; Refresh picks up the rest. Selection and scroll
  stay stable. Gate a poll against an inline rename with controlled ordering.
- **L4.** Remove and restore the root while running, including with dirty
  tabs. Message, Retry and recovery of the expanded set.
- **L5.** Polling cost: 200 expanded folders do not delay input.
- **Live (pending).** Italic rendering and the `→` fallback in macOS Terminal,
  Ubuntu Ptyxis and tmux; outside changes made from another terminal.

## Decisions made during implementation

Posted to the user before implementation; none blocked the work.

- `refresh_folder_panel` has no default key (F5 is Settings, Ctrl+R is
  Rename). It is reachable from the context menu, Folder Options and Actions,
  and can be bound in Settings.
- The context menu gains a fifth item, **Refresh**, below Delete, in the
  neutral role color. Folder Options shows **[Refresh] [Close]**.
- A root that exists but cannot be listed shows the reason instead of
  `Folder not found`, for example `Permission denied: PATH`.
- A folder modified less than two seconds before it was listed is listed
  again on the next check, so file systems with coarse timestamps do not
  hide a change made in the same tick.
- A shown folder that vanished keeps its rows until its parent is listed
  again (requested at once); the parent's listing removes it. Expanding a
  missing folder for the first time still shows the error row.
- A loop is drawn as the italic name followed by a dim ` → loop`.

## Implementation notes

- **Listing** (`src/app/folder/tree.rs`). `list_contents` reads the folder's
  `Stamp` (device, inode, modified and changed times, following links) before
  its entries. A symlink entry is resolved link by link by `resolve`, at most
  `HOP_LIMIT` (3) links, and keeps a `Link`: `Resolved` (with the target
  folder's device and inode), `Broken` (the first link's text), `TooMany` or
  `Unreadable`. Problems list as `Kind::Special`.
- **Rows.** `RowKind::Entry` carries a `Mark`: `Plain`, `Link`,
  `Problem(reason)` or `Loop`. `flatten` and `collect_wanted` keep the
  identities of the root and each displayed ancestor; a linked folder whose
  target identity is among them is a `Loop`, never expands and is never
  listed, even if saved as expanded.
- **Re-listing.** `Tree::apply_listing` replaces a listing in place (no
  `loading…` flicker), forgets expanded children that are no longer folders,
  queues the parent of a vanished shown folder (`take_relists`), and when the
  root fails drops every listing but keeps the expanded set as restoring
  state. While the root fails, late listings of other folders are ignored.
- **Polling** (`Panel::schedule`, `src/app/folder.rs`). Each tick records the
  folders whose rows are on screen (and the root, always). Every
  `POLL_INTERVAL` (2 s), when no check is outstanding, `checks_due` picks up
  to `POLL_LIMIT` (200) expanded, listed folders seen within `SEEN_WINDOW`
  (60 s), most recent first, and sends one `Request::Check` to the lister's
  worker. The worker re-reads each stamp and lists only changed or unreadable
  folders, then answers `Reply::Checked`. While the root is missing the root
  is listed instead.
- **Settling** (`Panel::settle`). After listings change the rows: an inline
  field (with no request outstanding) whose folder or renamed entry vanished
  is cancelled with `NAME no longer exists.`; a vanished selection moves to
  the nearest surviving entry, forward first; the selected row keeps its
  distance from the top of the panel.
- **Refresh** relists the root and every expanded folder; expanding a listed
  folder again relists it.
- **Missing root.** `Panel::root_message` replaces the rows with the red
  message and **[Retry]** (`Control::FolderRetry`, which runs Refresh). New,
  Rename, Delete and the context menu report the message instead.
- **Tab Details** reads `fs::canonicalize` of the active tab's path when the
  dialog opens and shows `Resolved path: …` under the path when they differ.
- **Status line.** Selecting a `Problem` row with the panel focused reports
  the reason once; Enter on it repeats it. Enter on a loop reports
  `NAME leads back to a folder above it.`

## Validation record

In progress on `0.3.0-stage5.dev.1`.
