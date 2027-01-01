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

## Implementation notes and amendments

Each item says what the first text of this stage said, what is built, and
why. All of them are choices or findings of the implementation. **The
user has not seen them.** The body above is corrected where it said
something else. No approved rule and no decision of the user is changed.

### Opening

- **A folder that is typed with files** (`ede ssh://web1/a ssh://web1/b/`)
  is refused at once when its address says that it is a folder: it has no
  path or ends with `/`. For the others ede has to ask the server first,
  and the refusal comes in the window.

### The panel

- **How a change is noticed.** The first text said "when their time
  changed". The time that SFTP reports has whole seconds, so a change in
  the second of the listing would be missed. A folder that changed within
  the last day is therefore listed once more, until a listing that is at
  least 2 seconds younger had the same time.
- **Folders that are not on screen are not checked,** and none is while
  the panel is collapsed. A folder that comes on screen is checked at the
  next round.
- **Every link is asked for its real path** (`REALPATH`), not only a link
  to a folder: the status line and the warning name it. A broken link reads
  `Cannot read link target: No such file`.
- **At most 50,000 entries, or 4 MiB of names, are read of one folder.**
  The first text named no end, and a server can send names for ever. 5,000
  are shown. The last row says `… N more not shown`, or `… N or more not
  shown` when ede stopped reading.
- **Four threads list,** and each asks about up to 32 entries at once. What
  was asked when the connection dropped gets no answer and is asked again
  after the reconnect.
- **`Not connected to web1`** stands in a folder that was not listed yet when
  ede does not try by itself (Paused, Needs you, Disconnected, or no login so
  far). When that is the opened folder, `[Retry]` below it connects. The first
  text had only the row `Waiting for web1…`.
- **Expanding a folder** without a connection makes ede try at once, like
  switching to a Session of the server ([stage 08](08_dropped_connections.md)).
  It stops no waiting for the user: with Needs you and Disconnected nothing
  happens.
- **A folder that is reached through a link** is noticed when the link leads
  elsewhere, although neither folder changed. For that its real path is asked
  for again at each check.
- **The heading** of a folder Session on a server is the Session's name with
  its tail when there is room, and the state word behind it.

### New File, New Folder, Rename

- **They run beside the window.** The first text did not say. The steps
  wait for the server on threads of their own, so that a slow server holds
  up no key. Quit waits for a rename that was sent.
- **The lock of the saves on servers** (`server-save.lock`,
  [stage 07](07_server_files.md)) is held from the last look to the end of
  the rename. A save of this ede to the same server waits while a rename
  runs or its result is not known. Why: a save that has just swapped its
  file would put the old name back.
- **A Tab is matched by the real path of its file.** Before the rename ede
  asks the server for the real path of each path that the profile has open
  there, so that Tabs that were opened through a link follow too. When new
  paths come up meanwhile it asks again, at most 3 times, and then says
  `Tabs in NAME are opening. Try again.`
- **A rename that the Tabs can not follow is taken back,** as locally. One that
  ede heard of only after a reconnect is not: it can be minutes old, and others
  can have gone on with the new name. The Tabs then keep the old path, and the
  status line says so.
- **A new file opens in its Tab from the panel,** and only when the user is
  still at the name field. Otherwise the status says `Created NAME on web1`.
  After half a second without an answer it says `Waiting for web1…`.
- **When the answer is lost** the status says `Connection to web1 lost. ede
  checks later whether logs was renamed.` The first text named only the
  result. ede asks until it has an answer. When both names are there, or
  neither, others worked there too and ede can not know: `Unable to check
  whether logs was renamed: both logs and old exist.`
- **New File and New Folder look first** whether the name is there. The servers
  do not say why they refuse it, and after a lost answer ede has to know that
  what is there is its own.
- **A change of capitals lists the folder** to see how the name is written, at
  most 100,000 entries, as the lock of the saves is held meanwhile.
- **A file that was made, but whose answer was lost,** does not open in a Tab
  after the reconnect. The user may be somewhere else by then.

### Delete

- **The list of what was counted** is in memory up to 1 MiB, and in a file
  without a name in the working folder beyond that. There is no limit of
  100,000 entries as for a folder on this computer. The list ends at 1 GiB, for
  a server that sends names for ever: `too many entries to delete at once`.
- **The checks are made in rounds.** Up to 32 removals are sent together, and
  each folder that they concern is checked right before the round. The first
  text asked for one check for each folder. Why: 100 ms for each request make
  a folder of 1,000 files last minutes.
- **The entry is also checked against what the panel showed.** The way that
  the panel shows must still lead to the noted real path when the deletion
  begins. Otherwise `NAME changed on web1; nothing was deleted`.
- **What holds the opened folder is not deleted,** also when it is reached
  through a link: `The folder root cannot be deleted.`
- **A save of this ede into the entry** is refused while the deletion runs
  with `Wait for the delete to finish.`, and a deletion waits for no save:
  `Wait for NAME to finish saving.` The path of the Tab is looked at first, and
  the real path of its file again right before the save writes.
- **The lock of the saves** is given up as soon as the deletion has begun. It
  can last long, and the saves to all servers would stand still.
- **Another Instance can save into a folder that this one is deleting.** While
  the lock is held it can not; after that nothing stops it. Its file is then
  removed when ede had counted a file of that name, or it stays and stops the
  deletion there. Its Tab keeps the text and says at the next look that the file
  is gone. Any other program can do the same, and a lock for the whole length of
  a deletion would stop every save to every server. **Accepted.**
- **Delete can be given up** as long as the dialog waits: with `[Cancel]`,
  Escape or a click beside it. The dialog's last line is `Waiting for web1…`
  then. What was removed by that moment is told: `Delete of logs was stopped
  after 3 entries. The rest is still on web1.`
- **The dialog.** A path that leads outside the opened folder reads `It is
  outside site, at /srv/shared/logs`. A link says `Its target is not
  touched.` A folder that could not be read says `Some folders could not be
  read.`, as locally. When the connection drops while ede counts: `Cannot
  delete NAME. Not connected to web1`.
- **After a cut** the number is exact when all answers had come. Otherwise it
  reads `after at least 37 entries`: a removal whose answer was lost may have
  been made. When nothing was removed: `Delete of NAME was cut off. It is still
  on web1.` When no answer came at all: `Some of it may be gone from web1.` When only the answer for the entry itself is missing: `It may be gone
  from web1.`
- **A deletion that ended early is told in every Session** of the window, also
  when its panel is not on screen any more.

### What the status line keeps

- **What became of a change stays.** `Delete of logs was cut off after 37
  entries…` and `Connection to web1 lost…` come at the same moment, and the
  second took the place of the first. The news of a connection now leaves
  such a line alone until the user's next key, and then the last news follow.

### Code

- **`src/ssh/` still writes no file** outside ede's ssh folder, as a test of
  [stage 05](05_ssh_settings.md) asks. The list of what was counted can
  become a file, so its code is in `src/editor/servers/noted.rs`.

### Find and Save As

- **Find gave the folder's path to the search of this computer** before this
  stage was complete: a folder with the same path here would have been
  searched. It gets no folder now.
- **Save As** starts in the opened folder of the server, for the Tabs of
  that Session only. A Tab of another Session can be of another computer. The
  folder of a Session on this computer is not used for a Tab of a server either.

### After the reviews

Two reviews of `3b604af` by readers who had not written the code. Neither
found a case in which ede deletes something that the user did not agree to.
What they found, and what changed:

- **A Tab did not follow a rename through a link.** When a folder in the *new*
  path of the file was a link, the next save was refused, as if the file had
  been replaced. Each Tab now looks once where its file is after a rename.
- **An old rename was taken back.** After a reconnect ede heard that the
  rename had been done, could not make the Tabs follow, and renamed back. By
  then others could have worked with the new name. It stays now.
- **A save into a deletion through a link.** The check knew the path that the
  Tab was opened with. A Tab that was opened through a link could save, be
  told `Saved`, and lose the file to the deletion that went on. The save now
  looks at the real path too. The case of another Instance is above, under
  Delete.
- **Words that said more than ede knew,** after a cut and after a lost answer:
  a rename counted as not done when both names or neither were there, `after 0
  entries`, and nothing about the entry itself.
- **The question about a lost answer was given up** when the lock could not be
  opened or a thread not started. The Tabs then kept the old path for good.
- **A delete that waited for the server could not be given up.** The dialog
  had no button that did anything.
- **A list without end:** a server could go on sending names while ede counted
  or looked for a name in capitals.
- **A folder that was collapsed while it waited** for a lost connection stayed
  at `Waiting for web1…` when it was expanded later.
- **A late answer took the keyboard.** A new file opened over the text that the
  user had gone back to, and the letters went into it.
- **A link that led elsewhere** was not noticed when both folders were as
  before.
- **Save As of a server's Tab** could start in the opened folder of this
  computer, when it was shown from a local folder's Session.
- **A deletion that was cut off in another Session** was told nowhere.
- **`Waiting for web1…` without anything that would end it,** when ede waits
  for the user.
- **The tree jumped to the selected row** when the connection dropped.
- **News of the connection were lost** when they came while the status line
  told of a change.
- **The README** showed a wrong heading and did not name the texts above.
- **Checks in the code without a test:** a save of another Instance, a page
  that is being saved into the folder, the last look before the entry itself
  is removed, a Session whose folder is only on the server, an old listing
  that comes late, a listing that was cut short. Each has one now.

What a third review, of these changes only, found in them:

- **Letters went into the wrong document.** The panel now opens a new file
  itself, and until its Tab was on screen the letters typed after its name went
  into the Tab that was there before. Keys do nothing now until the new Tab is
  there, as with a file of this computer, also when a file is opened from Open
  Remote.
- **Another row was selected after a late rename,** when the new name stands
  elsewhere in the tree. The next Delete asked about that one.
- **An answer was told nowhere** when the user had left the Session and was back
  before it came: the panel is a new one then. The window now decides whether
  somebody still waits for the answer, not the editor.
- **Small.** `after at least 0 entries`; nothing was said when the user asked for
  a second change while the first one waits; three sentences of the README, one
  of them wrong for a second Instance.

What a fourth review found in the changes after the third:

- **Another row could still be selected after a late rename,** when the user had
  gone to a row in the renamed folder, or when the folder was listed again
  before the answer. The selection now moves with the folder, and waits for the
  answer when the row of the old name is gone.
- **The mouse did nothing in the panel while a server was slow.** The name field
  stayed open and took every click. Whoever leaves a name that is on its way
  now closes the field, by a click or by Escape. ede still does what it was
  asked for, and the status line says what came of it. On this computer the
  answer comes at once, and nothing changed.
- **Small.** An answer in the moment of a change of Session was told nowhere.
  `Waiting for web1…` went away with the next key in the name field. Two
  messages had no test.

What a fifth review found in the changes after the fourth:

- **Letters could still go into the document.** When the folder was listed with
  the new name before the answer to a rename, or a dialog closed the name field,
  the document got the keyboard. Now the tree gets it whenever the field goes
  away. This is so for a folder of this computer, too.
- **The second press of a double-click was on the entry below** when the first
  one closed the field of a new name. It now stays with the first one's entry.
- **Small.** The status line did not say that a rename was done which the user had
  not waited for. Up and Down did nothing in a name that waits, and other keys
  removed `Waiting for web1…`. That text also came when ede was not connected
  and did not try to be.

A sixth review of those last changes found nothing of weight. Space and Enter in
what was left of a name opened the selected file once the tree had the keyboard,
a key or the wheel between two presses did not end the double-click, and in a
tree that was scrolled to its end the second press did nothing. All three are
corrected.

On a Mac a test made a file whose group is not one of the user's, and so without
the bit that it was about. The test now makes sure of the bit, and of the group.

The list that a deletion reads from also waits for the disk every 8 MiB, as all
that writes much does since
[Replace All was corrected](../../defects/replace_all_memory.md).

### From the final checks

[Stage 12](12_final_checks.md) corrected these:

- **Another spelling of a name.** On a server that takes two names for one entry
  (capitals, or an accent as a character of its own), Rename and Delete know a Tab
  that was opened under the other name, and a folder that was. The server says the
  same about both names and lists only one of them. Names are asked about only when
  they differ in capitals or in the form of their accents.
- **The heading** keeps a part of the server's name when the panel is narrow:
  `site… @ we…`.
- **Counting for Delete** keeps at most 64 MiB of paths and is refused beyond that.

## Validation record

Status: implemented on `stage/server_folders` at `0.5.0-dev.9`, based on
`e69161f` of `feat/ssh-and-unlimited-tabs`.

The checks ran on Linux with OpenSSH_9.6p1. The results and the planted
faults are the implementer's.

### Tests for each check

"panel" is `mod tests` of
[`src/app/folder/remote.rs`](../../../src/app/folder/remote.rs), "files" and
"noted" are those of [`src/ssh/files.rs`](../../../src/ssh/files.rs) and
[`src/editor/servers/noted.rs`](../../../src/editor/servers/noted.rs), "catalog" is
[`src/recovery/catalog/registry/server_tests.rs`](../../../src/recovery/catalog/registry/server_tests.rs),
"editor" is [`src/editor/servers/tests/`](../../../src/editor/servers/tests),
"window" is
[`src/runtime/server_files/folders.rs`](../../../src/runtime/server_files/folders.rs),
which runs the whole program with a screen, and "terminal" is
[`tests/terminal/ssh.rs`](../../../tests/terminal/ssh.rs). They use a real
`sshd` on this computer and are skipped where there is none.

| Check | Tests |
| --- | --- |
| C1 | window: `open_folder_in_open_remote`. editor: `a_folder_of_a_server_opens_in_a_session_of_its_own`, `a_folder_of_a_server_can_be_named_at_launch`. catalog: `a_folder_session_on_a_server_is_named_after_its_folder`. `src/lib.rs`: the refusals at launch. |
| C2 | panel: `folders_of_a_server_are_listed_as_those_here`, `a_large_folder_of_a_server_is_shown_in_part`, `many_folders_of_a_server_are_listed_side_by_side` (2,000 folders). files: `many_folders_are_listed_at_once`, `many_paths_are_asked_about_at_once`. |
| C3 | panel: `links_of_a_server_are_followed_there`. window: `the_panel_shows_a_folder_of_a_server`. |
| C4 | panel: `what_can_not_be_listed_disturbs_nothing_else`. window: `the_panel_shows_a_folder_of_a_server` (the opened folder is gone, and Retry). |
| C5 | editor: `something_new_is_made_on_the_server` (two file-creation masks). files: `entries_are_made_renamed_and_removed`. window: `the_panel_changes_a_folder_of_a_server`. |
| C6 | editor: `tabs_follow_a_rename_on_their_server`, `a_tab_that_opens_meanwhile_follows`, `a_rename_replaces_nothing`, `a_folder_that_moved_is_not_changed`, `a_rename_waits_for_nothing_that_goes_on`, `a_save_during_a_rename_goes_to_the_new_name`, `a_rename_that_tabs_can_not_follow_is_taken_back`, `an_answer_finds_the_user_elsewhere`, `quitting_waits_for_a_rename`. catalog: `a_rename_on_a_server_is_followed_on_that_server_only`, `a_save_on_the_server_holds_up_a_rename_there`. `src/document/server.rs`: `a_file_is_saved_after_a_rename_in_its_path`. |
| C7 | noted: all of its tests, the swaps in `a_folder_that_is_swapped_for_a_link_ends_the_removal`. editor: `an_entry_of_a_server_is_deleted`, `what_changed_since_the_question_stays`, `a_swapped_folder_stops_the_deletion`, `the_opened_folder_stays`, `unsaved_edits_in_it_ask_again`, `a_save_and_a_deletion_do_not_meet`, `a_deletion_is_finished_before_the_end`. |
| C8 | editor: `nothing_is_changed_without_a_connection`, `a_deletion_needs_the_connection`. panel: `a_listing_that_was_cut_off_changes_nothing`. window: `the_panel_waits_for_the_connection`, `the_panel_says_what_a_lost_connection_leaves`. |
| C9 | editor: `a_change_without_an_answer_is_looked_at_later`, `names_that_others_took_leave_it_open`, `a_lost_answer_is_asked_for_until_it_is_there`, `a_rename_is_not_taken_back_later`, `a_deletion_needs_the_connection`, `a_cut_after_the_last_request_leaves_it_open`. window: `the_panel_says_what_a_lost_connection_leaves` (300 files), `a_cut_deletion_is_told_in_another_session`. `src/app/notice.rs`: `an_outcome_outlasts_news_of_the_connection`. |
| C10 | panel: `a_check_finds_what_others_changed_on_a_server`, `a_folder_that_just_changed_is_listed_once_more`. window: `the_panel_shows_a_folder_of_a_server`. `src/app/folder.rs`: `only_folders_on_screen_are_checked_on_a_server`. |
| C11 | editor: `names_keep_their_bytes`, `capitals_of_a_name_can_change`. noted: `every_name_is_removed_by_its_bytes`. |
| C12 | window: `file_transfer_is_enough_for_the_panel`. |
| C13 | `src/recovery/catalog/codec.rs`: `server_folder_sessions_round_trip`. catalog: `ede_0_4_refuses_a_folder_session_on_a_server`. window: `the_panel_of_a_saved_session_asks_first`. |
| C14 | window: `a_large_folder_over_a_slow_connection`. |
| C15 | window: `the_panel_changes_a_folder_of_a_server` (100 columns), `a_narrow_panel_changes_a_folder_of_a_server` (60 columns), `open_folder_in_open_remote`. |
| C16 | terminal: `ssh_server_folder_is_opened_from_the_menu_and_changed`, `ssh_folder_address_opens_at_launch`. |
| Find, Save As | window: `find_says_that_a_folder_of_a_server_is_not_searched`, `save_as_starts_in_the_opened_folder`. `src/app/folder.rs`: `a_folder_of_a_server_is_for_the_tabs_of_its_session`. |

### Planted faults

Run on 2026-12-26 and 2026-12-28. Each fault was noticed by the tests named. Those that the
stage asks for:

| Fault | Tests that failed |
| --- | --- |
| A rename asks nothing first and uses `posix-rename` | `a_rename_replaces_nothing`, `an_answer_finds_the_user_elsewhere`, `capitals_of_a_name_can_change` |
| No second look before a delete | `an_entry_that_changed_is_not_removed`, `a_deletion_is_finished_before_the_end`, `a_deletion_needs_the_connection`, `a_save_and_a_deletion_do_not_meet`, `what_changed_since_the_question_stays` |
| The four actions wait without a connection | `nothing_is_changed_without_a_connection`, `a_deletion_needs_the_connection` |
| Links are followed in a delete | `a_folder_is_removed_with_all_that_is_in_it`, `a_folder_that_is_swapped_for_a_link_ends_the_removal`, `a_removal_without_a_connection_ends`, `a_swapped_folder_stops_the_deletion` |
| A folder is not checked before its entries go | `a_folder_that_is_swapped_for_a_link_ends_the_removal`, `a_removal_without_a_connection_ends`, `a_swapped_folder_stops_the_deletion` |
| A folder is compared only with its parent's real path | `a_folder_that_is_swapped_for_a_link_ends_the_removal`, `a_swapped_folder_stops_the_deletion` |
| The deletion lists each folder afresh | `a_large_folder_goes_in_rounds`, `what_was_not_noted_stays`, `what_changed_since_the_question_stays` |
| `posix-rename` for a change of capitals without a look at the listing | `capitals_of_a_name_can_change` |
| A cut delete is tried again | `a_deletion_needs_the_connection`, `the_panel_says_what_a_lost_connection_leaves` |

Added to these:

| Fault | Tests that failed |
| --- | --- |
| A folder and one inside it go in the same round | `a_folder_goes_after_what_is_in_it` |
| The number after a cut is always called exact | `a_removal_without_a_connection_ends` |
| The way to the entry is not compared again, nor with the opened folder | `the_opened_folder_stays`, `what_changed_since_the_question_stays` |
| The lock is asked for before the saves of this window are looked at | `a_save_and_a_deletion_do_not_meet` |
| A save may go into a running deletion | `a_save_and_a_deletion_do_not_meet`, `saves_into_the_target_block_or_wait` |
| A connection can end while a deletion needs it | `a_deletion_is_finished_before_the_end` |
| Tabs that open after the look at the server are not looked up | `a_tab_that_opens_meanwhile_follows`, `unsaved_edits_in_it_ask_again` |
| The real folder of the entry is not compared with what the panel showed | `a_folder_that_moved_is_not_changed` |
| Tabs are found by their path alone, not by where it leads | `a_folder_that_moved_is_not_changed`, `a_rename_replaces_nothing`, `tabs_follow_a_rename_on_their_server`, `the_opened_folder_stays`, `unsaved_edits_in_it_ask_again` |
| A rename does not look at saves that go on | `a_rename_waits_for_nothing_that_goes_on` |
| Saves go on during a rename | `a_change_without_an_answer_is_looked_at_later`, `a_save_during_a_rename_goes_to_the_new_name` |
| A Tab whose file moved with a folder above it can not be saved | `a_file_is_saved_after_a_rename_in_its_path` |
| A rename that the Tabs can not follow stays | `a_rename_that_tabs_can_not_follow_is_taken_back` |
| A request without an answer counts as done | `a_change_without_an_answer_is_looked_at_later`, `quitting_waits_for_a_rename` |
| It counts as not done | `a_change_without_an_answer_is_looked_at_later`, `quitting_waits_for_a_rename` |
| A file whose answer was lost opens in a Tab later | `a_change_without_an_answer_is_looked_at_later`, `an_answer_finds_the_user_elsewhere` |
| Quit does not wait for a rename | `quitting_waits_for_a_rename` |
| News of the connection covers what became of a change | `an_outcome_outlasts_news_of_the_connection`, `the_panel_says_what_a_lost_connection_leaves` |
| Folders that were on screen a moment ago are checked too | `only_folders_on_screen_are_checked_on_a_server` |
| Folders are checked while the panel is collapsed | `only_folders_on_screen_are_checked_on_a_server` |
| A folder that has just changed is not listed again | `a_folder_that_just_changed_is_listed_once_more` |
| Find searches this computer for the folder's path | `find_says_that_a_folder_of_a_server_is_not_searched` |
| Save As of a Tab of another Session starts in the folder | `a_folder_of_a_server_is_for_the_tabs_of_its_session` |

For what was changed after the reviews:

| Fault | Tests that failed |
| --- | --- |
| A Tab looks where its file is only when its old path had a link | `a_tab_follows_a_rename_through_a_link`, `a_file_is_saved_after_a_rename_in_its_path` |
| A rename that is known only after a reconnect is taken back | `a_rename_is_not_taken_back_later` |
| A save, or a new file, does not look whether its real path is being deleted; a deletion does not mark it | `a_save_through_a_link_does_not_meet_a_deletion` |
| New does not look first whether the name is there | `names_that_others_took_leave_it_open` |
| Both names, or neither, count as not renamed | `names_that_others_took_leave_it_open` |
| The question about a lost answer goes on without the lock | `a_lost_answer_is_asked_for_until_it_is_there` |
| Nothing is said when the connection ends while a rename is taken back | `a_rename_can_be_cut_off_while_it_is_taken_back` |
| A name in capitals is looked for without end | `capitals_are_not_looked_for_without_end` |
| The list of what was counted has no end | `a_list_has_an_end` |
| The number after a cut is always called exact | `a_removal_without_a_connection_ends`, `a_cut_after_the_last_request_leaves_it_open`, `a_deletion_can_be_given_up` |
| The entry itself counts as what is in it | `a_cut_after_the_last_request_leaves_it_open` |
| The editor does not hear that a delete was given up, or its thread goes on | `a_deletion_can_be_given_up` |
| Cancel only closes the dialog | `a_delete_that_waits_can_be_cancelled` |
| A deletion that ended early is told as an ordinary message | `a_cut_deletion_is_told_in_another_session` |
| The folder of a Session on a server is looked up on this computer, in the list or when it is entered | `a_session_of_a_missing_folder_can_be_entered` |
| The panel says `Waiting for web1…` when ede waits for the user | `a_folder_of_a_disconnected_server_offers_a_retry` |
| The tree goes to the selected row when the connection drops | `the_tree_does_not_jump_when_the_connection_drops` |
| What was asked over the lost connection is still waited for | `a_folder_that_was_collapsed_while_it_waited_is_listed` |
| A late answer opens the new file, or nothing says that ede waits | `a_late_answer_does_not_take_the_keyboard` |
| Save As of a server's Tab starts in a folder of this computer | `a_folder_of_this_computer_is_not_for_files_of_a_server` |
| An older listing replaces a newer one | `an_older_listing_does_not_replace_a_newer_one` |
| A listing that was cut short says what is gone | `a_cut_listing_collapses_nothing` |
| A link that leads elsewhere is not noticed | `a_link_that_leads_elsewhere_is_noticed` |
| News of the connection are lost behind an outcome | `an_outcome_outlasts_news_of_the_connection` |
| Keys go to the old Tab while a file of a server opens | `letters_after_a_new_file_do_not_go_into_the_one_before` |
| A late rename selects its row only when that is where the old one was; `Waiting for web1…` stays; nothing is said about a second change | `a_late_rename_keeps_its_row_selected` |
| `Waiting for web1…` covers that the connection was lost | `the_panel_says_what_a_lost_connection_leaves` |
| A new panel keeps an answer for the one before to itself | `an_answer_is_told_after_the_user_was_elsewhere` |
| What a lost answer turned out to be is not told | `a_rename_without_an_answer_is_told_later` |
| A row in a renamed folder does not stay selected | `an_entry_in_a_renamed_folder_stays_selected` |
| The nearest row is selected as soon as the old name is gone (two places) | `a_lost_rename_keeps_its_row_selected`, `the_selection_waits_for_the_answer_of_a_rename` |
| The selection waits for a new name after the answer, too | `the_selection_waits_for_the_answer_of_a_rename` |
| The name field stays open while a server is slow; Escape, a letter or the context menu says nothing | `the_panel_can_be_used_while_it_waits` |
| An answer on the way to another Session is told nowhere | `an_answer_on_the_way_to_another_session_is_told` |
| A lost connection is not told once the panel is gone | `an_answer_is_told_after_the_user_was_elsewhere` |
| The document gets the keyboard when the name field goes away | `letters_for_a_name_that_is_gone_change_no_text` |
| The second press of a double-click is for what is under the pointer | `a_double_click_below_a_new_name_opens_what_is_there` |
| Space or Enter opens a file when the name field has just gone away | `letters_for_a_name_that_is_gone_change_no_text` |
| A key or the wheel does not end that double-click; it counts only when the row has another number | `the_second_press_after_a_name_is_for_the_same_entry` |
| A rename that the user did not wait for is not told | `a_late_answer_does_not_take_the_keyboard`, `keys_in_a_name_that_waits` |
| Down stays in a name that waits, or Enter says nothing | `keys_in_a_name_that_waits` |
| The context menu says nothing, or `Waiting for web1…` without a connection | `the_panel_says_what_it_waits_for` |
| A refused name is told below the field and in the status line | `a_refused_name_is_told_once` |
| The list of a deletion does not wait for the disk | `little_of_a_long_list_waits_for_the_disk` |

### Regression

All tests, after the last change of the code, on GitHub's Linux: 2,356 passed,
none failed, 33 are ignored in ordinary runs. 2,032 of them are unit tests, 226
use a terminal.

Clippy is clean for Linux and for the macOS target.

The new unit tests ran six times side by side. Tests that were too strict about
time, or did not wait until ede takes keys, were corrected; three of those were
older. The unit tests of `src/ssh/`, of the window,
the editor, the panel and the catalog also ran as an ordinary user with 256
open files allowed (`ulimit -Sn 256`): 1,101 passed, none failed. The two
new terminal tests ran 20 times beside four busy loops without a failure.

### Not run

- The runs side by side and the planted faults on a Mac.
- A server that ignores capital letters, on Linux.
  `capitals_of_a_name_can_change` acts like one there, and has a real one
  where the test's file system is such (GitHub's Mac).
- The live checks of [stage 12](12_final_checks.md).
