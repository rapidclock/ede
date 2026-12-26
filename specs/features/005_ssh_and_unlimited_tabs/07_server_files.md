# 07 — Server files

Stage version `0.5.0-dev.7`. Base `feat/ssh-and-unlimited-tabs` with stages
04 and 06 merged. Implementation branch `stage/server_files`.

## Outcome

**Open Remote** opens a file on a server. It opens in a Session tied to that
target; the user edits a full copy on this computer and saves it back over
SFTP, with the same care as a local save. Pins, groups, line numbers,
highlighting, Find and copy and paste work as for any Tab. Save As in a
server's Session saves on that server, and **Save Copy to This Computer…**
writes a copy here.

Not in this stage: reconnecting by itself (stage 08), folders (stage 09),
folder search and Follow (stage 10), and the Reconnect button after
reopening ede (stage 11). Where this stage needs a stand-in for them, the
text says **Until stage N**.

## Terms

- **Local Session.** A Session of files on this computer, as in 0.4.0.
- **Server's Session.** A Session tied to one target. Its named Tabs are
  files on that server. It can also hold untitled Tabs and HTTP(S) Tabs.
- **Server Tab.** A Tab of a file on a server.
- **Same target.** Two Sessions are on the same target when their target
  name is the same, and the user name and the port that were typed with it
  (or their absence) are the same. `ssh://web1/…` and `ssh://rt@web1/…` are
  two targets, even when ssh would use `rt` for both.

## Commands and where things open

| Command | Where | Meaning |
| --- | --- | --- |
| **Open** | File menu | Always this computer. |
| **Open Remote…** | File menu; replaces Open Remote File… | A server over SSH, or an HTTP(S) address. |
| **Save**, **Save As** | File menu | Where the Tab's Session is. |
| **Save Copy to This Computer…** | File menu, under Save As | A copy on this computer; only in a server's Session. |

The File menu reads: New, Open, Open Remote…, Save, Save As, Save Copy to
This Computer…, Recovery, Retry refresh, Quit. The command keeps the
shortcut and the settings key of Open Remote File.

| What is opened | From a local Session | From a Session on web1 |
| --- | --- | --- |
| A file on this computer (Open) | A Tab in that Session | A new local Session |
| A file on web1 (Open Remote) | A new Session on web1 | A Tab in that Session |
| A file on another server (Open Remote) | A new Session on that server | A new Session on that server |
| An HTTP(S) address (Open Remote) | A Tab in that Session | A Tab in that Session |

- "A new Session on that server" is new each time; ede does not look for
  an existing Session on the target.
- A Session is created only when the file opens. A login that fails or is
  cancelled leaves no Session.
- A new Session on a target is named as a new local Session is, followed by
  ` @ NAME`: `Session 3 @ web1`. With a typed user or port the tail is
  ` @ rt@web1` or ` @ web1:2222`. Rename changes only the part before
  ` @ `; the tail is not stored in the name and can not be typed into it.
  Every place that shows a Session's name shows the tail.
- ede connects from this computer, never through the server of the Session
  the user is in. Only a jump host in the user's options adds a step.

## Open Remote

One dialog with two steps. It has the padding of one blank cell inside its
left and right edges; the highlight bar and the rule run from edge to edge.

### Step 1: pick a server or type an address

```text
┌ Open Remote ─────────────────────────────────────────────────────────┐
│ Pick an SSH server, or type an ssh:// or http(s):// address below    │
│ > web1          rt@web1.example.com                       ssh config │
│   db-staging    deploy@10.0.4.17:2222                     ssh config │
│   backup        backup.example.net                        ssh config │
│   buildbox      rt@buildbox.lan                           ede target │
│                                                                      │
│──────────────────────────────────────────────────────────────────────│
│ Address                                                              │
│                                                      [Open] [Cancel] │
└──────────────────────────────────────────────────────────────────────┘
```

- The list holds SSH servers only: ede's targets, then the hosts of the
  ssh config, as on the Targets page of Settings (same order, same text
  after the name). The right column says `ede target` or `ssh config`.
  With no server it holds the dim line `No SSH servers yet. Add one in
  Settings > SSH, or type an address below.`
- Focus starts on the list when it has rows, else on Address. Tab moves
  between the list, Address and the buttons. Up and Down move in the list;
  typing while the list has the focus goes to Address.
- **Enter on a server**, a double click on it, or **Open** while the list
  has the focus: ede logs in (asked by the user, [stage
  06](06_logging_in.md)) and shows step 2 at the user's home folder there.
  While it logs in the first line reads `Connecting to web1…` and Escape
  cancels. A failure is shown on the first line, in the error color, with
  the text of stage 06, and the dialog stays.
- **Address** takes what could be typed at launch:

  | Typed | Result |
  | --- | --- |
  | `ssh://web1/srv/data/report.csv` | Logs in and opens that file. |
  | `ssh://rt@files.example.net:2222/srv/x` | The same with a user and a port. |
  | `ssh://web1` | **Until stage 09:** first line `No path given. Opening a server folder comes in a later version.` Stage 09: the home folder opens. |
  | `ssh://web1/~/notes.txt` | First line, error color: `An address needs the full path from the top of the server, not ~.` |
  | `https://example.com/notes.md` | As Open Remote File did in 0.4.0. |
  | Anything else | `Must be ssh://, http:// or https://.` |

- With HTTP(S) turned off, an HTTP(S) address gives `HTTP(S) is turned
  off. Turn it on in Settings > Remote > HTTP.` The setting "Open remote
  files" of that page is renamed **Open HTTP(S) addresses**; its key in
  `config.toml` stays `[remote] enabled`. `Opens read-only.` is shown under
  an HTTP(S) address as in 0.4.0.
- SSH needs no switch in Settings.

**Addresses.** `ssh://[USER@]SERVER[:PORT][/PATH]`.

- `SERVER` is a target's name, or any host name or address; IPv6 in `[ ]`.
  It follows the rules of a target's Name in stage 05, so it can not start
  with `-`. `USER` follows the rules of User, `PORT` is 1 to 65,535. An
  IPv6 address is given to `ssh` without the brackets.
- `PATH` starts at the top of the server and is taken as typed, byte for
  byte. Nothing is decoded: `%20` is those three characters, and `?` and
  `#` are part of the name.
- A user or port that is not typed is not passed to `ssh`: the target, the
  ssh config or ssh's defaults decide.
- Errors: `Not an ssh:// address: REASON` with one of `no server name`,
  `the server name has a character ede does not allow`, `the port must be
  1 to 65535`, `the user name has a character ede does not allow`.

### Step 2: pick the file

```text
┌ Open Remote ─────────────────────────────────────────────────────────┐
│                                                                      │
│   backups/                                                           │
│ > site/                                                              │
│   notes.txt                                                          │
│                                                                      │
│──────────────────────────────────────────────────────────────────────│
│ Server web1  rt@web1.example.com                            [Change] │
│ Path   /home/rt/                                                     │
│ [Up]                                                 [Open] [Cancel] │
└──────────────────────────────────────────────────────────────────────┘
```

- This is the Open dialog of 0.4.0, listing the server: the same list,
  paging, `[Up]`, Path field, coloring of the typed path, completion and
  messages.
- The **Server** row names the target and, dim, `USER@HOST[:PORT]` as `ssh`
  reports them for it. **[Change]** returns to step 1 with that server
  selected.
- **Path** accepts a full path, a name relative to the folder shown, and
  `~` or `~/…` for the home folder on the server.
- In a server's Session the dialog opens at step 2 on that server, in the
  folder of the Tab on screen (or the home folder), without a new login.
- While a folder is being read its rows show `Reading…`; a folder that can
  not be read shows the server's reason on the first line, as today.
- A folder with more than 50,000 entries, or more than 4 MiB of names,
  shows the first ones read and the first line `Showing 50,000 entries.
  Type a name to open another.`
- The home folder is what the server answers for `.`.
- **Open Folder** is added to both steps in stage 09.

### After Open

- The Tab appears at once, loading, as an HTTP(S) Tab does. The status
  line shows `Opening notes.txt from web1… 12.4 of 200 MiB`. Closing the
  Tab cancels.
- Then `Opened notes.txt from web1`, or `Opened notes.txt in a new Session
  on web1` when a Session was created.
- A file that is already open in the Session gets the focus instead of a
  second Tab. Whether it is the same file is decided by the path the
  server reports for it, compared byte for byte.
- Errors go to the status line as `Open NAME on web1: REASON`, with the
  server's reason (`No such file`, `Permission denied`) or the reason a
  local open would give (not a regular file, not text, too large).

### Open in a server's Session

The Open dialog there has the first line `On this computer. A file opens
in a new local Session.` The file opens in a new local Session and the
status line reads `Opened todo.txt in a new Session on this computer`.

### At launch

- `ede ssh://web1/etc/hosts ssh://web1/srv/app.conf` starts with one new
  Session on web1 holding both. Questions of `ssh` appear over the empty
  Session.
- Files given together must come from one place. HTTP(S) addresses can
  join either. Otherwise ede refuses before it starts:
  `ede: files on this computer and on web1 cannot be opened together;
  start ede once for each` or `ede: files on web1 and on db1 cannot be
  opened together; start ede once for each`.
- A bad address refuses the launch with the text of the Address field
  after `ede: `.
- ede never connects at launch unless an address was given.
- **Until stage 11**, a server's Session that comes back when ede is
  reopened is not connected. Its Tabs show `Not connected to web1. Press
  Enter to connect.` in place of text; Enter logs in and loads the Tab.

## Reading a file

1. `REALPATH` and `STAT`: the path must be a regular file. ede notes the
   size, the modification time (whole seconds), the permissions, the owner
   and the group. A link is followed; the Tab keeps the path as given and
   the path it leads to.
2. The disk reserve of a local open applies (`insufficient working disk
   space`).
3. The file is read into a new file in the Instance's `work` folder (mode
   0600) with up to 64 read requests in flight, each of the size the server
   allows (32 KiB when it does not say).
4. `STAT` again. When the size or the time differ from step 1, ede reads
   once more from the start; when they differ again, the open fails with
   `Open NAME on web1: the file kept changing while it was read`.
5. The file read becomes the Tab's working copy without another copy, and
   from here the Tab is opened as a local file is: the same checks, the
   same limits, the same working files.

The working copy is complete. Nothing else is fetched while the user reads,
edits, searches or undoes.

## Saving

Save on a server Tab follows the steps of a local save
([`src/document/save.rs`](../../../src/document/save.rs)), carried out on
the server. The old file stays whole until the new one is complete.

1. **Is it still the file that was opened?** `REALPATH` of the path as
   given must still answer the path the Tab leads to (a link that now
   points elsewhere is a change). `LSTAT` of that path must show a regular
   file with the size, time, permissions, owner and group ede noted. If
   so, ede reads the file from the server and compares it with what it
   noted, byte for byte, because a time in whole seconds can hide a
   change. Any difference: [conflict](#conflicts).
2. **Can ede replace it faithfully?** See [Files ede does not
   replace](#files-ede-does-not-replace).
3. **Room.** When the server answers `statvfs@openssh.com`, the free space
   must exceed the new size by 1 MiB: else `Insufficient disk space on
   web1`.
4. **Write a new file beside it.** `OPEN` with create-and-fail-if-exists
   and mode 0600, named `.ede-save-XXXXXXXX` (8 random hexadecimal digits)
   in the same folder. Write the text with up to 64 requests in flight.
5. **Give it the old file's permissions** (`FSETSTAT`), and its owner and
   group when they differ from the new file's. Read them back (`FSTAT`);
   when they are not as asked: `Save As required: unable to preserve
   ownership or permissions`.
6. `fsync@openssh.com` when the server offers it, then `CLOSE`.
7. **Check again.** ede takes a lock and keeps it through step 9, so that
   two Instances can not both pass this check for one file. A local save
   holds the profile's file-save lock for the same steps
   (`open_file_save_lock` in [`src/recovery.rs`](../../../src/recovery.rs)).
   A server save uses a lock file of its own beside it,
   `server-save.lock`, taken in the same way: these steps cross the
   network, and a server that stops answering must never hold up saves
   and renames of files on this computer, in this Instance or another.
   Renames on a server (stage 09) take the same lock. Then `REALPATH` and
   `LSTAT` as in step 1: unchanged since step 1, else conflict. The lock
   is released when step 9 ends or the Connection does; the 60-second
   rule of [the SFTP client](#the-sftp-client) bounds that.
8. **Swap.** `posix-rename@openssh.com` of the new file onto the old path.
   This is the one step that changes the user's file.
9. **Confirm.** `LSTAT` the path: a regular file of the size written, with
   the permissions asked. These values become what ede notes for the next
   save. The status line reads `Saved NAME to web1`.

- A failure before step 8 leaves the user's file untouched. ede removes
  its new file and reports as a local save does (`Save failed: REASON`
  with the Save As offer).
- A failure at step 8 or 9 where ede can not tell whether the swap
  happened is reported as today's uncertain save; stage 08 resolves it
  after the reconnect by comparing the file.
- A server without `posix-rename@openssh.com` can not swap in one step.
  ede does not save over files there: `Save As required: web1 cannot
  replace a file in one step`. Save As to a new name works.
- A `.ede-save-` file that a cut connection left behind is removed by the
  Connection at its next login, before anything else is done: the
  Connection keeps the paths of the files it created and could not remove,
  and removes those that are still regular files. This does not wait for
  the Tab's next save, and it works when the Tab was closed meanwhile. One
  left by a crash or a quit of ede stays, as locally; the README says what
  the name means.
- Saves of several Tabs run one after another on one Connection.

### Save As

```text
┌ Save As (new path) ──────────────────────────────────────────────────┐
│ > logs/                                                              │
│   public/                                                            │
│   README.md                                                          │
│──────────────────────────────────────────────────────────────────────│
│ Server web1  rt@web1.example.com                                     │
│ Path   /home/rt/site/                                                │
│ [Up]                                                 [Save] [Cancel] │
└──────────────────────────────────────────────────────────────────────┘
```

- In a server's Session, Save As saves on that server, for a server Tab,
  an untitled Tab and an HTTP(S) Tab alike. The dialog is the Save As
  dialog of 0.4.0 listing the server, with the **Server** row and no
  Change button. It keeps the edges of 0.4.0 (no padding).
- An existing name is refused as today. Whether a name exists is always
  asked of the server (`LSTAT`); ede never decides it by comparing names,
  so a server that ignores capital letters is handled by its own answer.
  The preview shows the spelling the server lists.
- Steps: as Saving, without steps 1, 2, 5 and 7. The new file keeps mode
  0600, as a file made by a local Save As does. The swap is the plain
  `RENAME`, which fails when the name exists; ede also asks with `LSTAT`
  just before it.
- The Tab then is that file, as locally.

### Save Copy to This Computer…

Enabled in a server's Session, for every kind of Tab. It opens the Save As
dialog for this computer with the title `Save Copy to This Computer` and
the first line `On this computer. The Tab stays where it is.` It writes the
Tab's text as it stands to a new file (an existing name is refused), and
changes nothing about the Tab: not its file, not whether it has unsaved
edits. Status: `Saved a copy of NAME to PATH on this computer`.

### Conflicts

The dialog of 0.4.0, `Save conflict — work retained`, with `[Keep
Editing] [Open Saved Version] [Save As]`. Open Saved Version opens the
server's file as it is now in a comparison Tab; Save As is the server's
Save As. One case has a fourth button, Overwrite: a Tab whose kept edits
came back onto a file that changed meanwhile ([stage
11](11_quit_and_reopen.md#save-after-the-file-changed)). No other
conflict has it.

### Files ede does not replace

Replacing a file by a new one loses what the new one can not carry. As
locally, ede refuses and offers Save As:

| Found | How | Text |
| --- | --- | --- |
| More than one hard link | Below | `Save As required: multiple hard links` |
| Set-user-ID, set-group-ID or sticky bit | The permissions from `LSTAT` | `Save As required: special permissions or flags` |
| An ACL | Below | `Save As required: extended attributes, ACLs or filesystem flags` (the text of a local save) |
| The check gave no usable answer | Below | `Save As required: unable to check hard links and ACLs on web1` |

This is the list of the approved rules: ACLs, several hard links, special
permission bits. **Extended attributes and security labels are not
checked on a server, and a save does not carry them**: the new file gets
what the server gives a new file in that folder. A local save refuses
such files; over SFTP there is no dependable way to see them (`ls` shows
no sign of a `user.*` attribute on Linux, and `getfattr` is not installed
on common systems). The README says so.

The check runs before every save over an existing file.

- **When the login allows commands**, ede runs one read-only command in
  the form of [stage 06](06_logging_in.md#commands-on-the-server).
  Whether it does is asked of the Connection (`are_allowed` of stage
  06). No answer there means that the Connection ended, which is a drop
  and not a login that allows only file transfer. The
  Connection asks `uname -s` once. The command is `LC_ALL=C ls -ldn --
  PATH`, and `LC_ALL=C ls -lden -- PATH` when the answer was `Darwin`.
  The path is written into the script inside single quotes by one
  function, which turns each single quote of the path into `'\''`;
  nothing else of a path can end the quotes. The function is `quoted`
  in `src/ssh/command.rs`, there since stage 06, which needs it for the
  command of its changed-key dialog.
  - The first line must be ten permission characters, at most one further
    character, blanks, and a number, which is the link count.
  - On every system but macOS, a `+` after the permission characters
    means an ACL. A `.` (a security label) and no character are accepted.
  - On macOS an `@` there means extended attributes and can hide the `+`,
    which is why `-e` is added: it prints each ACL entry on a line of its
    own after the first. Any further line means an ACL.
- **When the login allows only file transfer**, ede reads the listing of
  the file's folder and takes the link count from the file's line, which
  must begin as above. ACLs can not be seen there; the README says so.
- **No usable answer** refuses the save with the text of the table: a
  command that fails or prints a first line of another form; a folder with
  more than 50,000 entries, or a line of another form, on a
  file-transfer-only login. ede does not guess. Save As to a new name
  always works.

## What works as it does locally

- Pins, groups, the strip, the Tabs pane, line numbers, highlighting (by
  the file's name and text), Go To, Find and Replace in the Tab and across
  the Session's Tabs, undo, multiple carets, the clipboard. Copy in a
  local Session and paste in a server's Session, and the reverse, work:
  the clipboard belongs to the Instance.
- Sleeping (stage 03): a server Tab sleeps and wakes with its working
  copy; waking needs no connection.
- **Changes made on the server by others.** The server Tab on screen is
  checked every 5 seconds (`LSTAT` of its file), and any server Tab when
  the user switches to it. What follows is what follows a change on disk
  today, with the texts `Changed on web1; refreshing` and `File refresh
  failed: REASON`. A Tab with unsaved edits is not refreshed; the save
  check catches the difference.
- **Moving Tabs between Sessions.** The rules of 0.4.0 stay. In addition:
  - a server Tab moves only to a Session on the same target:
    `notes.txt is on web1 and can only move to a Session on web1`;
  - a Tab of a file on this computer moves only to a local Session:
    `todo.txt is on this computer and cannot move to a Session on web1`;
  - untitled Tabs and HTTP(S) Tabs move to any Session;
  - a group moves only when every Tab in it may; the text names the first
    Tab that may not.
- **HTTP(S) Tabs in a server's Session** are fetched from this computer,
  never through the server: `http://localhost` there means this computer.

## Connections

- The first thing that needs a target in an Instance logs in; everything
  else on that target in the Instance shares the Connection. It ends when
  the last Session on the target is closed, or the Open Remote dialog
  closes without a Session using it, and when ede quits.
- A Connection whose socket is gone
  ([stage 05](05_ssh_settings.md#edes-ssh-folder)) ends like a lost one.
- **Until stage 08**, a lost connection is reported once, `Connection to
  web1 lost: REASON`. Tabs stay as they are, with their working copies.
  The next Save or Open Remote in that Session logs in again and may show
  `ssh`'s questions; the refresh check does not log in. Stage 08 replaces
  this paragraph.
- **A target that is gone.** A Session remembers whether its target was an
  ede target ([Saved state](#saved-state)). When it was, and Settings no
  longer has an ede target of that name, no login is started for the
  Session, by the user or otherwise: `buildbox is no longer a target in
  Settings > SSH. Add it again to connect, or close this Session.` This
  is a final result for stage 08. Otherwise the name would be handed to
  `ssh` as a plain host name and could reach another machine. A host that
  was removed from the ssh config fails in `ssh` with its own message.
- When the server's key had changed and the user's options allowed the
  login (stage 06), the Session's name is followed by ` (key changed)` in
  the Sessions pane.

## The SFTP client

- Version 3, written for ede in `src/ssh/sftp.rs`, synchronous, on the
  `ede-ssh` thread of the Connection. No new crate.
- Requests: `OPEN`, `CLOSE`, `READ`, `WRITE`, `LSTAT`, `STAT`, `FSTAT`,
  `FSETSTAT`, `OPENDIR`, `READDIR`, `REMOVE`, `RENAME`, `REALPATH`, and the
  extensions `posix-rename@openssh.com`, `fsync@openssh.com`,
  `statvfs@openssh.com`, `limits@openssh.com` when the server names them
  in its greeting. Stage 09 adds `MKDIR` and `RMDIR`.
- At most 64 requests in flight. Every answer must carry the number of a
  request in flight and a type that fits it.
- When a request is in flight and no byte arrives from the server for 60
  seconds, the Connection is ended and counts as dropped (stage 08). A
  file transfer program that hangs while the connection itself still
  answers is not noticed by `ssh`.
- An answer longer than 256 KiB, an unknown number, a wrong type or a
  length that does not add up ends the Connection: `web1 sent an answer
  ede does not understand`.
- Names from a listing that are empty, `.`, `..`, or contain `/` or a NUL
  are left out.
- Paths and names are bytes. ede never changes their spelling. For
  display, bytes that are not UTF-8 are shown as today's local names are.
- The server's error texts are shown without control characters.

## Saved state

- A Session record gains the target: name, typed user (may be empty),
  typed port (0 for none), and what the name was when the Session was
  made: an ede target, a host of the ssh config, or neither. It is written as a new record kind, `7`, so a
  Session on a target makes ede 0.4.x refuse the profile with `Unknown
  session record kind`, as approved. Kind `8`, for folders, comes in
  stage 09. Local Sessions are written as before.
- A named Tab in such a Session holds a path on the server. The audit
  requires it to be absolute.
- A Tab's saved view (caret, scroll) is kept as for local Tabs.

## README

Open and Open Remote; the address form with examples; the table of where
things open; saving and its checks, including the full read before each
save and what that costs for large files; which files ede does not
replace, that extended attributes and security labels are not kept by a
save on a server, and what is not checked on file-transfer-only logins;
that a file named `.ede-save-` followed by 8 characters is an unfinished
save and can be deleted when no ede is saving there; Save Copy to This
Computer; the renamed HTTP(S) setting; that 0.4.x does not open a profile
with a server's Session.

## Acceptance and checks

The fixture servers of stage 06 serve a temporary folder. A fault hook in
the SFTP client names each step of Reading and Saving; a test can end the
`ssh` process at a step, or make the step fail.

| Check | Criterion |
| --- | --- |
| C1 | **Open and edit.** A file opened through the dialog (step 1, step 2) and through a typed address shows its text; edit, Save, and the server's file has the new bytes, the old permissions, and no `.ede-save-` file is left. Files of 0 bytes, 1 byte, 64 KiB ± 1 and 64 MiB round-trip exactly, with and without a byte-order mark and with CRLF. |
| C2 | **Where things open.** Every cell of the table, with the status texts; a failed or cancelled login leaves no Session; a second Open Remote of the open file focuses its Tab. |
| C3 | **Addresses.** A table of addresses: each accepted form, IPv6, user and port, the literal `%`, `?` and `#`, every error text, a server name starting with `-`. `-l` and `-p` reach `ssh` only when typed. |
| C4 | **Launch.** Two files on one server; a server file with an HTTP(S) address; the three refused mixes with their texts; no `ssh` is started by a launch without an address. |
| C5 | **Changed on the server before Save.** Changed content with a new time; changed content with the same size and the same whole-second time (set back with `touch`); permissions changed; file removed; file replaced by a folder: each gives the conflict dialog and leaves the server's file as the other party left it. The three choices work. |
| C6 | **Cut at every step.** For each step of Saving, the connection is ended at that step: the server's file is byte for byte the old or the new text, never anything else; the Tab keeps its edits; the leftover `.ede-save-` file is gone right after the next login, also when the Tab was closed before it; Save then succeeds. The same for each step of Reading: the open fails cleanly and leaves no working file. |
| C7 | **Files ede does not replace.** With commands: a second hard link, a set-group-ID bit and an ACL (`setfacl` on the Linux CI runner, `chmod +a` on the macOS one, where the file also carries an extended attribute so that `@` hides the `+`) each refuse with their text and leave the file untouched. A file with only a `user.*` extended attribute is saved. Without commands: the hard link is refused; a file with an ACL is saved. **No usable answer:** a stand-in `ls` that prints nothing, prints a line of another form, or fails refuses the save with the "unable to check" text; so does a stand-in server whose listing lines have another form, and a folder of 50,001 entries on a file-transfer-only login. The parser is unit-tested on recorded lines of GNU, BusyBox, macOS and FreeBSD `ls` and of OpenSSH's listing. A path with blanks, single and double quotes, a backslash, `$( )`, a backquote and a line break reaches `ls` as one argument and runs nothing. |
| C8 | **Links.** Saving through a link replaces the file it leads to and keeps the link. A link that is redirected between open and save is a conflict, also when the file it used to lead to is unchanged, and also when it is redirected between steps 4 and 7 (fault hook). |
| C9 | **Names.** Names with bytes that are not UTF-8, blanks and a leading `-` open from the list and save back under the same bytes. On a server folder that ignores capital letters (macOS CI, or skipped with a reason), Save As to `README.MD` beside `README.md` is refused as an existing name. |
| C10 | **Save As and Save Copy.** Save As of a server Tab, an untitled Tab and an HTTP(S) Tab in a server's Session creates the file on the server and the Tab becomes it; an existing name is refused, also when it appears during the save. Save Copy writes a local file and leaves the Tab, its path and its unsaved state as they were. |
| C11 | **No posix-rename.** Against a stand-in server that does not name the extension, Save refuses with its text and Save As works. |
| C12 | **Changes by others.** A file changed on the server refreshes a clean Tab on screen within 6 seconds and a clean Tab in the background when it is shown; a Tab with edits is not refreshed. No request is sent for Tabs that are not on screen. |
| C13 | **Moving.** Each rule of Moving Tabs between Sessions, for a single Tab, a multiple selection and a group, with the texts. |
| C14 | **Shared Connection.** Two Sessions on one target in one Instance use one `ssh` process; a second Instance uses its own. Closing the last Session ends the process within 5 seconds. |
| C15 | **A hostile or broken server.** Against a stand-in: an answer of 300 KiB, an unknown request number, a wrong type, a listing with `../x` and an empty name, a file that grows while it is read, a size that does not match the bytes sent, a server that stops answering a request while `ssh` stays up (the Connection ends after the 60 seconds, shortened for the test). ede ends the Connection or the open with its text and writes nothing outside its `work` folder. |
| C16 | **As locally.** Pin, group, sleep and wake (stage 03's forced sleep after every editing step), highlight, Find and Replace across the Session, copy in a local Session and paste in a server's and back. |
| C17 | **Saved state.** Round trip of record kind `7` with each of the three kinds of name; a Session made from an ede target refuses to log in after the target is deleted or renamed in Settings, with its text, and starts no `ssh`; the same name as a plain host name does start one. The audit refuses a relative path; a 0.4.0 reader refuses the catalog with `Unknown session record kind` (this needs a frozen copy of 0.4.0's record decoder, added to `registry/ede_0_4.rs`: [stage 02's](02_saved_tab_list.md#for-later-stages) frozen code decodes with the current `codec.rs`); a profile without a server's Session is still written in the 0.4.x form at rest (stage 02). |
| C18 | **Dialogs.** Interface tests of both steps, the Server row, Change, the padding, the first lines, `Reading…`, the 50,000 entry line, Save As and Save Copy, at 100 and at 60 columns. |
| C19 | Terminal tests: the whole path from the File menu to a saved server file; a launch with an address. |
| Speed | Recorded, not gated: open and save of 1 MiB and 64 MiB against the local fixture. |
| Regression | The commands of stage 05; every 0.4.0 test of Open Remote File passes under the new name. |

Mutation checks:

- With the byte-for-byte comparison of step 1 removed, the same-second
  case of C5 fails.
- With step 7 removed, a test that changes the file after step 4 fails.
- With the `REALPATH` comparison removed from steps 1 and 7, C8 fails.
- With "no usable answer" treated as "save", C7 fails.
- With the lock taken out of steps 7 to 9, a test with two Instances
  that both stand before step 7 (fault hook) lets both swap; with it, the
  second sees a conflict.
- With the profile's file-save lock used in its place, a local save in a
  second Instance waits while a server save stands at step 8 against a
  frozen proxy; with the lock of its own it completes at once.
- With the check for a deleted ede target removed, C17 fails.
- With the swap done as remove-then-rename, C6 fails.
- With the single-quote rule removed from the function that writes a
  path into a script, C7 fails.
- With the check of an answer's request number removed, C15 fails.
- With the same-target rule reduced to the name, C13 fails for
  `rt@web1` against `web1`.

## For later stages

- Stage 08 queues Save, Open and the refresh check while a Connection is
  down, and resolves an uncertain save.
- Stage 09 adds Open Folder to both steps, record kind `8` and the home
  folder for `ssh://web1`.
- Stage 10 gives the step-2 dialog a Follow button.
- Stage 11 replaces `Press Enter to connect` with the Reconnect button.

## Validation record

Status: pending. Design draft; no check has been run.
