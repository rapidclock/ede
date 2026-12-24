# 09 — Server folders

Stage version `0.5.0-dev.9`. Base `feat/ssh-and-unlimited-tabs` with stage 08
merged. Implementation branch `stage/server_folders`.

## Outcome

Open Remote opens folders too. A folder on a server opens in a new folder
Session on that target, with the folder panel of 0.4.0 listing the server.
**New File**, **New Folder**, **Rename** and **Delete** act on the server.
The panel names the server, so it is always clear where they act.

This replaces the "Until stage 09" texts of stage 07.

## Opening a folder

- **Open Folder** is added to both steps of the Open Remote dialog:

```text
│ Address                                                              │
│                                        [Open] [Open Folder] [Cancel] │
```

```text
│ Server web1  rt@web1.example.com                            [Change] │
│ Path   /home/rt/                                                     │
│ [Up]                                   [Open] [Open Folder] [Cancel] │
```

  In step 1 it acts on the Address field. In step 2 it opens the folder
  that is selected in the list, or the folder in Path when nothing is
  selected, as Open Folder does in the Open dialog.
- A typed address that names a folder opens it; **Open** and **Open
  Folder** both do, as `ede path/to/folder` does locally.
- `ssh://web1` with no path opens the home folder on web1. While such an
  address is in the field, the first line reads `No path given: opens your
  home folder on web1.` `ssh://web1/` is the top of the server.
- A folder always opens in a **new** Session on that target, from a local
  Session and from a server's Session alike, also when it is on the same
  server and when the same folder is already open (0.4.0 does the same
  locally).
- The Session is named after the folder, with the tail of stage 07: `site
  @ web1`; a second one `site (2) @ web1`. Clearing its name restores the
  folder's name. The Sessions list shows the folder after the name: `site
  @ web1  /home/rt/site`.
- At launch, a folder address must be the only path, without stdin or
  `--follow`, as a local folder must: `ede ssh://web1/home/rt/site`.
- Status: `Opened site in a new Session on web1`.
- The folder is saved as record kind `8`: the Session's target (stage 07)
  and the folder's path on the server as it was given, with `.` and `..`
  resolved in the text and links left in place.

## The panel

```text
│README.md ×│                                                   │ [site @ web1] [Tabs] [Menu] [Quit]
────────────────────────────────────────────────────────────────────────────────────────────────────
site @ web1           [⚙]│   1 # site
[+File] [+Dir] [Ren]     │   2
> logs                   │   3 Files for example.com.
> public                 │   4 Run deploy.sh after every change.
> templates              │   5
- deploy.sh              │
- nginx.conf             │
- README.md              │
```

Everything the README of 0.4.0 says about the panel holds, with the
server's file system in place of this computer's. The differences:

| Subject | On a server |
| --- | --- |
| Heading | The Session's name with its tail, and the state word of stage 08 when not Connected. |
| Listing | `OPENDIR` and `READDIR`. A folder shows its first 5,000 entries, as locally. Names are bytes and are never respelled. |
| Links | An entry that is a link is asked about once more (`STAT`, and `REALPATH` for a linked folder). A broken link, or one the server refuses to follow, shows the red `-` and the server's reason. The server follows chains; the three-link limit of the local panel does not apply. A linked folder that leads to the opened folder or above it is marked `loop`, by comparing the paths the server reports. |
| Changes made by others | Folders on screen are checked every 5 seconds (`LSTAT`), at most 64 per round, and listed again when their time changed. **Refresh** lists every expanded folder at once. |
| Not Connected | The tree stays as it was last seen. Expanding a folder that was not listed yet shows the row `Waiting for web1…` and lists it after the reconnect. After a reconnect every expanded folder is listed again. |
| The opened folder is gone | `Folder not found` with **Retry**, as locally. |
| Folder Options | **Show hidden files** and **Show action buttons**, saved with the Session. |
| Double click on a file | Opens it as a Tab in the Session (a file on the same target). |

## New File, New Folder, Rename, Delete

They work on the selected row as locally, through the buttons, the context
menu and the keys. The rules for typed names are those of 0.4.0. On a
server:

- **They need the Connection.** In any state but Connected they are
  refused at once with `Not connected to web1`. They never wait and never
  run later by themselves.
- **New File** creates the file with `OPEN`, create-and-fail-if-exists,
  mode 0666 (the server applies its file-creation mask), and opens it in a
  Tab. **New Folder** is `MKDIR` with mode 0777.
- **Rename** never replaces another entry. ede asks the server whether the
  new name exists (`LSTAT`) and then uses the plain `RENAME`, which fails
  when it does. As locally, every Tab open on the entry or inside it moves
  with it, with its unsaved edits, in every Session and Instance of the
  profile that is on the same target; a file that is still saving, or
  whose save waits, must finish first: `Wait for NAME to finish saving`.
- **Delete** removes a file, or a folder with everything in it, for good.
  - The confirmation focuses **Cancel**. For a folder it first counts the
    files and subfolders by listing them; **Delete** is offered when the
    count is complete. The dialog's first line names the server:

```text
┌ Delete on web1 ──────────────────────────────────────────────────────┐
│ Delete the folder logs with 214 files and 3 folders?                 │
│ /home/rt/site/logs                                                   │
│ This cannot be undone.                                               │
│ [Delete] >Cancel<                                                    │
└──────────────────────────────────────────────────────────────────────┘
```

  - The second confirmation for open Tabs with unsaved edits inside it is
    that of 0.4.0 (**Delete Anyway**).
  - Links are removed, never followed (`REMOVE` on the link).
  - Just before deleting, ede asks about the entry again. When its kind,
    size, time or permissions differ from what the confirmation showed,
    nothing is deleted: `NAME changed on web1; nothing was deleted`.
  - **ede removes only what it counted.** The count for the confirmation
    keeps the list of entries (in a working file when it is long), and the
    deletion removes those and nothing else. An entry that appeared since
    is left; its folder then can not be removed, and the deletion stops
    there with the server's reason.
  - **A folder is entered only when it is still a real folder in its
    place.** SFTP names every entry by its full path, so a folder that
    someone swaps for a link during the deletion would lead ede elsewhere.
    At the confirmation ede notes the real path of the entry to delete
    (`REALPATH`). Before it removes the entries of a folder, the entry
    itself when it is a folder and every folder inside,
    `LSTAT` must say that folder is a folder and not a link, and its
    `REALPATH` must be exactly the noted path, a `/`, and the folder's
    path below the entry. A link put in the place of the folder, or of
    any folder above it, leads somewhere else and fails this comparison.
    The check is made again before the folder itself is removed.
    Otherwise the deletion stops: `NAME changed on web1; deletion stopped
    after N entries`.
  - A folder's check and the removals in it are separate requests. A
    swap that lands between them is not caught; no SFTP client can close
    that gap. The README says so, in the part about deleting on a server.
  - Files are removed with `REMOVE` and emptied folders with `RMDIR`,
    deepest first. The first error stops it; the status says how much was
    removed, and a long deletion shows its progress, as locally.
  - Tabs of deleted files stay open with their text and edits, as locally.
- **A dropped connection in the middle.** Nothing is retried by itself.
  - Delete: `Delete of NAME was cut off after 37 entries. The rest is
    still on web1.`
  - New File, New Folder, Rename, when the request was sent and no answer
    came: after the reconnect ede asks the server about the names involved
    and reports what it finds, `Renamed OLD to NEW on web1` or `OLD was
    not renamed`, and for New `Created NAME on web1` or `NAME was not
    created`. Tabs move only when the rename is confirmed.
- **Inside a linked folder** that leads outside the opened folder, they
  work and warn with the real path as the server reports it, as locally.
- The opened folder itself can not be renamed or deleted from its panel.
- A login that allows only file transfer can do all of this; no command is
  run on the server for the panel.

## Capital letters and odd names

- Whether a name exists is always the server's answer (`LSTAT`), never a
  comparison of names by ede. On a server that ignores capital letters, a
  New or Rename to a name that differs only in capitals from an existing
  entry is refused as existing.
- **Changing only the capitals of a name** (`readme.md` to `README.md`).
  On such a server the new name "exists": it is the entry itself, and the
  plain `RENAME` fails, because OpenSSH's server makes it from a link and
  a removal. ede handles exactly this case: the two names are equal when
  capitals are ignored, the server answers `LSTAT` for the new name, and
  the folder's listing, read again, holds **no** entry spelled exactly as
  the new name. Then ede uses `posix-rename@openssh.com`, which here can
  only respell the entry. In every other case a name that exists is
  refused. Without that extension: `web1 cannot change only the capitals
  of a name`. On a server that tells capitals apart the new name does not
  exist and the rename is the ordinary one.
- Typed names are UTF-8. An entry whose name is not UTF-8 is listed,
  opened, renamed and deleted by its exact bytes.

## Folder search

**Until stage 10**, a Find with the scope Current session in a server's
folder Session searches the Tabs and adds `Files that are not open were
not searched on web1` to the Summary.

## README

"Folder sessions" gains a part "On a server": opening, the name, the table
of differences, the four actions with their rules, what happens on a
dropped connection, and that nothing is installed or run on the server for
the panel. About Delete it says plainly: ede removes what it counted, and
checks each folder before it goes in; someone who can change that folder
on the server at the very moment of the deletion could still redirect one
removal, which is true of every program that deletes over SFTP.

## Acceptance and checks

| Check | Criterion |
| --- | --- |
| C1 | **Opening.** Open Folder from step 1 with an address, from step 2 with a selected folder and with a typed path; an address that names a folder through Open; `ssh://web1` opens the home folder and `ssh://web1/` the top; from a local Session and from a Session on the same server a new Session is created each time; names `site @ web1` and `site (2) @ web1`; clearing the name; the Sessions list row; the launch rule and its refusals. |
| C2 | **Listing.** A folder with 5,001 entries shows 5,000 and the notice of 0.4.0. A tree of 2,000 folders expands without the interface waiting. Entries sort as locally. Hidden files follow the option. |
| C3 | **Links.** A link to a file, to a folder inside, to a folder outside, a broken link, a chain of five links, and a link back to the opened folder (`loop`): marks, colors, the reason in the status line, expansion, and refusal of New inside the loop, as locally. |
| C4 | **Unreadable.** A folder without read permission shows the server's reason when expanded and does not break its siblings. The opened folder removed: `Folder not found`, Retry works after it is back, expanded folders return. |
| C5 | **New File and New Folder.** Created on the server with the expected permissions for two different file-creation masks; an existing name is refused under the field; the new file opens in a Tab and saves. |
| C6 | **Rename.** A file and a folder; an existing name is refused and nothing is replaced, also when the name appears between the question and the rename (fault hook); Tabs on the entry and inside a renamed folder follow with unsaved edits, in a second Session and a second Instance on the same target; a Session on another target with the same path is untouched; a file with a waiting save is refused with its text. |
| C7 | **Delete.** A file; a folder of 300 entries with the count in the confirmation; the confirmed folder itself replaced, after the confirmation, by a link to a look-alike folder with the same listing (nothing in the look-alike is removed); a link to a folder (only the link goes); unsaved Tabs inside (second confirmation); the entry changed after the confirmation (nothing deleted); a file inside that can not be removed (stops, reports the count). **Swap:** a fault hook replaces a subfolder by a link to a folder outside the opened folder, once before ede enters it and once after two of its files are gone: the deletion stops with its text and the outside folder keeps every file. The same with the link put in the place of a folder **above** the one ede is working in (two levels up), while the deletion is deep inside. **Only what was counted:** a file created in a subfolder after the confirmation is still there afterwards, and the deletion stops at that subfolder. |
| C8 | **Not Connected.** In each state of stage 08 the four actions are refused with their text and send nothing; expanding waits and fills after the reconnect; the tree is listed again after a reconnect. |
| C9 | **Cut in the middle.** The proxy cuts during a delete of 300 entries: the status text with the count, no retry, the rest still there. A rename and a New whose answer is lost: both outcomes are reported correctly after the reconnect (the stand-in server decides which happened), and Tabs move only in the confirmed case. |
| C10 | **Changes by others.** A file created, removed and renamed on the server appears in an expanded folder within 6 seconds; folders that are not on screen cause no request. |
| C11 | **Names.** Entries with bytes that are not UTF-8, blanks, a leading `-` and a line break are listed, opened, renamed and deleted by their exact bytes. On a folder that ignores capital letters (macOS CI, or skipped with a reason): New `README.MD` beside `README.md` is refused; a rename that changes only capitals succeeds, the listing shows the new spelling, and an open Tab follows. On a folder that tells capitals apart, a rename to a name that differs only in capitals from **another** entry is refused and nothing is replaced, also against a stand-in server that answers `LSTAT` for the new name while its listing holds that exact spelling. |
| C12 | **File transfer only.** C2, C5, C6 and C7 pass against the server that allows no commands, and no command is attempted. |
| C13 | **Saved state.** Round trip of record kind `8` with the panel state; a 0.4.0 reader refuses the catalog (with the frozen copy of 0.4.0's record decoder in `registry/ede_0_4.rs`, which [stage 07](07_server_files.md#acceptance-and-checks) adds, or which this stage adds if it is not there); reopening ede restores the Session's panel width, options and expanded folders (shown after connecting; stage 11 adds the Reconnect button). |
| C14 | **Slow link.** With 100 ms added to each direction by the proxy, a folder of 5,000 entries lists in under 5 seconds and the interface answers keys within 100 ms meanwhile. |
| C15 | **Panel and dialogs.** Interface tests: the heading with tail and state word, the action buttons, the delete dialog with `on web1`, the `Waiting for web1…` row, both Open Remote steps with Open Folder, at 100 and 60 columns. |
| C16 | Terminal tests: open a server folder from the menu, create, rename and delete a file in the panel; a launch with a folder address. |
| Regression | The commands of stage 05; every local folder panel test of 0.4.0. |

Mutation checks:

- With the question before a rename removed and `posix-rename` used, C6
  fails (an entry is replaced).
- With the second look before a delete removed, C7 fails.
- With the four actions allowed to wait while not Connected, C8 fails.
- With links followed during a delete, C7 fails (the linked folder's
  contents would go).
- With the folder check before entering removed, C7's swap case fails.
- With the check comparing a folder only with its parent's real path,
  C7's swap of a folder above fails (the outside folder loses files).
- With the deletion listing folders afresh instead of using the counted
  list, C7's last case fails.
- With `posix-rename` used whenever the names differ only in capitals,
  without the look at the listing, C11's last case fails.
- With a retry after a cut delete, C9 fails.

## Validation record

Status: pending. Design draft; no check has been run.
