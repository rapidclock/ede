# 05 — Symlinks and external changes

Final stage version `0.3.0-stage5`. Base `feat/folders` with stages 01–04
merged. Implementation branch `stage/folders_symlinks_refresh` when authorized.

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

## Validation record

Pending. The stage is a design draft.
