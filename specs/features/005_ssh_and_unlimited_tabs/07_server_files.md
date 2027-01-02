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
  two targets, even when ssh would use `rt` for both. What the name was
  when the Session was made (an ede target, a host of the ssh config or
  neither) makes no difference.

## Commands and where things open

| Command | Where | Meaning |
| --- | --- | --- |
| **Open** | File menu | Always this computer. |
| **Open Remote…** | File menu; replaces Open Remote File… | A server over SSH, or an HTTP(S) address. |
| **Save**, **Save As** | File menu | Where the Tab's Session is. |
| **Save Copy to This Computer…** | File menu, under Save As | A copy on this computer; only in a server's Session. |

The File menu reads: New, Open, Open Remote…, Save, Save As, Save Copy to
This Computer…, Recovery, Retry refresh, Quit. Open Remote keeps the
shortcut and the settings key of Open Remote File (`open_url`). Save Copy
to This Computer has the new command id `save_copy`. In a local Session
the menu shows it as disabled, and choosing it says `Save Copy to This
Computer is for Sessions on a server. Use Save As here.`

| What is opened | From a local Session | From a Session on web1 |
| --- | --- | --- |
| A file on this computer (Open) | A Tab in that Session | A new local Session |
| A file on web1 (Open Remote) | A new Session on web1 | A Tab in that Session |
| A file on another server (Open Remote) | A new Session on that server | A new Session on that server |
| An HTTP(S) address (Open Remote) | A Tab in that Session | A Tab in that Session |

- "A new Session on that server" is new each time; ede does not look for
  an existing Session on the target.
- A new Session is made once the server has said that the path leads to
  a regular file, before the file is read. When the file then does not
  open, or its Tab is closed while it loads, the Session is taken back
  and the Session that was on screen before returns. A Session that got
  another Tab meanwhile stays. A login that fails or is cancelled, and a
  path that is no file, leave no Session.
- A new Session on a target is named as a new local Session is, followed by
  ` @ NAME`: `Session 3 @ web1`. With a typed user or port the tail is
  ` @ rt@web1` or ` @ web1:2222`. Rename changes only the part before
  ` @ `; the tail is not stored in the name. A name that holds ` @ ` is
  refused for a server's Session, when it is made and when it is renamed:
  `A Session's name cannot contain " @ ". ede adds the server's name itself.`. Every
  place that shows a Session's name shows the tail.
- ede connects from this computer, never through the server of the Session
  the user is in. Only a jump host in the user's options adds a step.

## Open Remote

One dialog with two steps. It has the padding of one blank cell inside its
left and right edges; the highlight bar and the rule run from edge to edge.
A box of 40 columns or fewer has no padding, because it needs every cell
for its buttons.

The **Open** dialog for this computer has the same padding, with the
same rule for a small box. Save As, Save Copy to This Computer, Follow
File and Export Retained Copy keep the edges of 0.4.0. The background of
an error in these dialogs goes from edge to edge and covers only the rows
that its text needs.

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
  Settings > SSH, or type an address below.`, on two rows when one is too
  short.
- The targets are listed at once. The ssh config is read on a thread of
  its own, and its hosts arrive after the targets. Until then a list
  without targets holds the dim line `Reading ~/.ssh/config…`. The
  selection stays on its server when the hosts arrive.
- Focus starts on the list when it has rows, else on Address. Tab moves
  between the list, Address and the buttons. Up and Down move in the list,
  and bring the focus back to it from Address; typing while the list has
  the focus goes to Address.
- **Enter on a server**, a double click on it, or **Open** while the list
  has the focus: ede logs in (asked by the user, [stage
  06](06_logging_in.md)) and shows step 2 at the user's home folder there.
  While it logs in the first line reads `Connecting to web1…`. Escape
  then only ends the login; the dialog stays, and a second Escape closes
  it. Another choice (a server of the list, or an edit of the address) ends
  the login too, because it was for something else. A failure is shown from the first line on, in the error color, with
  the text of stage 06, and the dialog stays. A long reason is shown
  whole: it takes up to 3 rows and moves the list down. The next typed
  character takes it away.
- An address stays on screen until ede knows whether it leads to a file:
  `Connecting to web1…`, then `Opening report.csv from web1…`. So nothing
  that is typed meanwhile goes into the file, and a wrong address can be
  corrected. An error reads `Open NAME on web1: REASON`. The login stays for
  the next try, until the dialog closes.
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

- `ssh://` is taken in small and in capital letters.
- `SERVER` is a target's name, or any host name or address; IPv6 in `[ ]`.
  It follows the rules of a target's Host in stage 05 (letters, digits,
  `.`, `_`, `-` and `:`), so it can not start with `-`. `USER` follows the
  rules of User, `PORT` is 1 to 65,535. An IPv6 address is given to `ssh`
  without the brackets.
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
  selected. Tab goes from the list to Path and then to `[Change]`, so that
  Path follows the list as in the dialogs for this computer.
- A box that is too short for the rule drops the Server row. `[Change]`
  then stands with the buttons: `[Up]      [Change] [Open] [Cancel]`.
- **Path** accepts a full path, a name relative to the folder shown, and
  `~` or `~/…` for the home folder on the server. A path with `..` is
  kept as typed, as locally: `/home/rt/site/data/../`.
- In a server's Session the dialog opens at step 2 on that server, in the
  folder of the Tab on screen (or the home folder). It uses the Session's
  Connection, and logs in when there is none. While it logs in, the first
  line reads `Connecting to web1…`.
- While a folder is being read the list holds the one dim row `Reading…`;
  a folder that can not be read shows the server's reason on the first
  line, as today. When the list is empty, a long reason is shown whole,
  over the rows of the list.
- A press on `[Cancel]` or `[Change]` that is held while a list arrives
  still works when it is released.
- A folder with more than 50,000 entries, or more than 4 MiB of names,
  shows the first ones read and the first line `Showing 50,000 entries.
  Type a name to open another.` The number is the number of entries that
  are shown, which is lower when the 4 MiB were reached first.
- The listings of the last 4 folders are kept while the dialog is open,
  for the previews of typed paths and for paging. They are read again
  when the dialog is opened again.
- A file opens by its typed path also when a folder above it can not be
  listed: for a server ede asks only whether each part is a folder.
- The home folder is what the server answers for `.`.
- **Open Folder** is added to both steps in stage 09.

### After Open

- The Tab appears once the server has said that the path leads to a
  regular file. It is loading then, as an HTTP(S) Tab is. No preview of
  the text is shown while the file comes. The status line shows
  `Connecting to web1…`, then `Opening notes.txt from web1…`, then with
  the amount: `Opening notes.txt from web1… 12.4 of 200 MiB` (in KiB for
  a file under 1 MiB). Closing the Tab cancels.
- At most 3 files are read from one server at the same time. The others
  wait for their turn.
- A file whose first piece is not text is refused at once, without
  reading the rest.
- **Files named at launch** have no dialog that waits. When their login has
  taken its time, and another Session is on screen or the Tab on screen has
  unsaved changes, they open without taking the focus, and ede says
  `NAME is open in its Session on web1`.
- Then `Opened notes.txt from web1`, or `Opened notes.txt in a new Session
  on web1` when a Session was created.
- A file that is already open in the Session gets the focus instead of a
  second Tab. Whether it is the same file is decided by the path the
  server reports for it, compared byte for byte.
- Errors that come later than the dialog, and those of a launch, go to the
  status line as `Open NAME on web1: REASON`, with the server's reason (`No such file`, `Permission denied`) or the words of a
  local open: `Cannot open this file type` for what is no regular file,
  `Cannot open binary file` for what is no text, and the local texts for
  a file that is too large.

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
- The same name with another typed user or port is another place:
  `ede: files on web1 and on rt@web1 cannot be opened together; start ede
  once for each`.
- A bad address refuses the launch with the text of the Address field
  after `ede: `. So does an address without a path.
- Piped input can join: `cat x | ede ssh://web1/etc/hosts` puts the piped
  text into the new Session on web1, as a Tab of its own.
- `--follow ssh://…` is refused until stage 10: `ede: following a file on
  a server comes in a later version`.
- ede never connects at launch unless an address was given.
- A server's Session that comes back when ede is reopened is not
  connected, and says so in place of its Tabs' text ([stage
  11](11_quit_and_reopen.md#after-reopening)).

## Reading a file

1. `REALPATH` and `STAT`: the path must be a regular file. ede notes the
   size, the modification time (whole seconds), the permissions, the owner
   and the group. A link is followed; the Tab keeps the path as given and
   the path it leads to.
2. The disk reserve of a local open applies (`insufficient working disk
   space`).
3. The file is read into a new file in the Instance's `work` folder (mode
   0600) with up to 64 read requests in flight, each of the size the server
   allows (32 KiB when it does not say, and never more than 255 KiB). The
   piece at the start of the file is checked first: when it is not text,
   the open fails there.
4. `STAT` again. When anything that ede noted differs from step 1, or the
   file had fewer or more bytes than its size said, ede reads once more
   from the start; when that happens again, the open fails with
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
   replace](#files-ede-does-not-replace). Whether the server can swap in
   one step is looked at here too.
3. **Room.** When the server answers `statvfs@openssh.com`, the free space
   must exceed the new size by 1 MiB: else `Insufficient disk space on
   web1`.
4. **Write a new file beside it.** `OPEN` with create-and-fail-if-exists
   and mode 0600, named `.ede-save-XXXXXXXX` (8 random hexadecimal digits)
   in the same folder. Before the text is written ede looks at the empty
   file:
   - `FSTAT`: when others can use it, ede sets 0600 once more. When they
     still can, and could not use the old file in that way, the save fails
     with `unable to keep the new file private`.
   - The check for an ACL of [Files ede does not
     replace](#files-ede-does-not-replace), on the new file: a folder can
     give one to every new file in it. `Save As required: the folder on web1
     gives a new file an access list`. No usable answer refuses the save with
     the text of that table.

   Then the text, with up to 64 requests in flight, each of 32 KiB.
5. **Give it the old file's permissions** (`FSETSTAT`), and its owner and
   group when they differ from the new file's. Read them back (`FSTAT`);
   when they are not as asked: `Save As required: unable to preserve
   ownership or permissions`. A size other than that of the text is `web1
   did not keep the whole text`.
6. `fsync@openssh.com` when the server offers it, then `CLOSE`.
7. **Check again.** First the save waits until the backup of its text has
   ended ([stage 11b](11b_unsaved_edits_after_a_crash.md#when)). Then ede
   takes a lock and keeps it through step 9, so that two Instances can not
   both pass this check for one file. A local save
   holds the profile's file-save lock for the same steps
   (`open_file_save_lock` in [`src/recovery.rs`](../../../src/recovery.rs)).
   A server save uses a lock file of its own beside it,
   `server-save.lock`, taken in the same way: these steps cross the
   network, and a server that stops answering must never hold up saves
   and renames of files on this computer, in this Instance or another.
   Renames on a server (stage 09) take the same lock. With the lock:
   - When the old file's time is not clearly older than this save, its text
     is read and compared once more: a second change in the same second
     leaves no other sign.
   - ede asks once more for other names, an access list and flags of the old
     file (step 2). Somebody can have made one while the new text was on its
     way, and the file's size and time do not show it. This comes after the
     text, which can take long to read. As long as the time can still not
     show a change, the text is compared again after the answer.
   - `REALPATH` and `LSTAT` as in step 1: unchanged since step 1, else
     conflict. A changed file says so before it says that it has another
     name by now.

   The lock is released when step 9 ends or the Connection does. Steps
   7 to 9 together have 10 minutes, and each request has the 60 seconds of
   [the SFTP client](#the-sftp-client). A profile has one such file for all
   servers. So a server that stops answering at step 8 can hold up the saves
   on other servers, in every Instance of the profile, for up to those 60
   seconds, and one that sends a large old text once more over a slow line for
   up to the 10 minutes. Some servers allow one command at a time beside the
   files. When a search has that one, ede releases the lock, waits for its
   turn and begins this step again.
8. **Swap.** `posix-rename@openssh.com` of the new file onto the old path.
   This is the one step that changes the user's file.
9. **Confirm.** `LSTAT` the path: a regular file of the size written, with
   the permissions, the owner and the group asked. With another time than
   the new file had, its text is read and compared. These values become
   what ede notes for the next save. The status line reads `Saved NAME to
   web1`. A file that is another one is reported as an uncertain save: the
   swap has happened, and somebody else was there after it.

- A failure before step 8 leaves the user's file untouched. ede removes
  its new file and reports as a local save does (`Save failed: REASON`
  with the Save As offer).
- **A save that is given up** (Discard, Quit) ends. Before step 8 nothing is
  changed. From step 8 on, the answer is waited for 5 more seconds; then
  the Connection is ended, because the server could otherwise still do what
  nobody expects any more. The removal of the new file has 5 seconds too.
- A failure at step 8 or 9 where ede can not tell whether the swap
  happened is reported as today's uncertain save; stage 08 resolves it
  after the reconnect by comparing the file
  ([when the file is another one by then](#from-the-final-checks)).
  **Until stage 08**, the next Save after a swap that did happen finds the
  new text on the server and is a conflict.
- A server without `posix-rename@openssh.com` can not swap in one step.
  ede does not save over files there: `Save As required: web1 cannot
  replace a file in one step`. Save As to a new name works.
- The new file is closed before it is removed. Some servers do not remove an
  open file.
- A `.ede-save-` file that a cut connection left behind is removed at
  the next login to that server, before anything else is done: the
  Instance keeps, in memory and for each server, the paths of the files
  it created and could not remove, and the next Connection removes those
  that are still regular files. This does not wait for
  the Tab's next save, and it works when the Tab was closed meanwhile. One
  left by a crash or a quit of ede stays, as locally; the README says what
  the name means.
- Saves of several Tabs run one after another on one Connection. A save
  on a server runs beside a save on this computer and beside a save on
  another server.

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
  an untitled Tab and an HTTP(S) Tab alike. What counts is the Session of
  the Tab that is saved. Quit asks about the Tabs of every Session: it then
  names the server (`… on web1`), and a Save As of such a Tab shows and uses
  that server. For a Tab of a local Session, while a server's Session is on
  screen, the first line ends with ` on this computer`. The dialog is the Save As
  dialog of 0.4.0 listing the server, with the **Server** row and no
  Change button. It keeps the edges of 0.4.0 (no padding).
- Save As of an HTTP(S) Tab there says `Saved saved.txt to web1`. The
  Tab is a file of the server then, and its text comes from there.
- An existing name is refused as today. Whether a name exists is always
  asked of the server (`LSTAT`); ede never decides it by comparing names,
  so a server that ignores capital letters is handled by its own answer.
  The preview shows the spelling the server lists. The dialog says
  `NAME: Destination exists. Enter a new name`.
- Steps: as Saving, without steps 1, 2, 5 and 7. Of the two checks of step
  4 only the mode is set once more, and nothing is refused: there is no old
  file whose readers the new one could exceed. The folder's path is
  resolved first (`REALPATH`), and once more just before the rename and
  after it: when it leads to another folder by then, the save is a
  conflict. The new file keeps mode
  0600, as a file made by a local Save As does. The swap is the plain
  `RENAME`, which fails when the name exists; ede also asks with `LSTAT`
  before it writes and just before the rename. A name that appeared
  meanwhile gives `Save failed:` with the Save As offer, and the file
  that appeared stays. Before the rename the save waits for the backup of
  its text, as in step 7.
- The Tab then is that file, as locally.

### Save Copy to This Computer…

Enabled in a server's Session, for every kind of Tab, and shown as
disabled in a local Session. It opens the Save As
dialog for this computer with the title `Save Copy to This Computer` and
the first line `On this computer. The Tab stays where it is.` It writes the
Tab's text as it stands to a new file (an existing name is refused), and
changes nothing about the Tab: not its file, not whether it has unsaved
edits. Status: `Saved a copy of NAME to PATH on this computer`. A name
that appeared after the dialog closed gives `Could not save a copy of
NAME: PATH already exists`.

### Conflicts

The dialog of 0.4.0, `Save conflict — work retained`, with `[Keep
Editing] [Open Saved Version] [Save As]`. The status line reads `NAME
changed on web1. Your edits are still in this Tab.` Open Saved Version
opens the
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
| A file flag of macOS, such as `hidden` | Below | `Save As required: special permissions or flags` |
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
  The same command tells whether the login allows any, when nobody has
  asked yet. It can take 30 seconds. So can one on a login where a search
  has asked and not waited as long (`ask` in `src/ssh/command.rs`). A
  login that gives no answer even then is treated like one that allows
  only file transfer. The end of the Connection is a drop, and no answer.
  One command asks everything, because a slow start-up file holds up each
  one: `uname -s`, then `[ -e PATH ] || exit 44`,
  and then `ls -lnd -- PATH`, with
  `-lndeqO` when the answer was `Darwin`, all with `LC_ALL=C
  LS_BLOCK_SIZE=1 BLOCK_SIZE=1`. There `-q` keeps a line break in
  the name from looking like another line of output, and `-O` shows the
  file flags. What `ls` says counts only when it is about the file that
  SFTP sees: nothing at the path (status 44), another owner or group, or
  another size mean that the commands of this server see other folders, and
  the login is treated like one that allows only file transfer. An ACL is
  refused also when only the size differs.
  The path is written into the script inside single quotes by one
  function, which turns each single quote of the path into `'\''`;
  nothing else of a path can end the quotes. The function is `quoted`
  in `src/ssh/command.rs`, there since stage 06, which needs it for the
  command of its changed-key dialog.
  - The first line must be ten permission characters, at most one further
    character, blanks, and a number, which is the link count. A link
    count of 0 is no usable answer.
  - On every system but macOS, a `+` after the permission characters
    means an ACL. A `.` (a security label) and no character are accepted.
    Any other character there is no usable answer.
  - BusyBox `ls` prints no sign for an ACL. `ls --help` tells that it is
    that one, and then `getfacl -cp -- PATH` is asked. Any line beside
    `user::`, `group::` and `other::` means an ACL. One that fails is no
    usable answer. On a server without `getfacl` nothing can show an ACL,
    and a save drops it.
  - On macOS an `@` there means extended attributes and can hide the `+`,
    which is why `-e` is added: it prints each ACL entry on a line of its
    own after the first. Any further line means an ACL.
- **When the login allows only file transfer**, ede reads the listing of
  the file's folder and takes the link count from the file's line, which
  must begin as above. It stops reading when it has found that line.
  ACLs can not be seen there; the README says so.
- **No usable answer** refuses the save with the text of the table: a
  command that fails or prints a first line of another form; on a
  file-transfer-only login a file whose line is not among the first
  50,000 entries of its folder, or a line of another form. ede does not
  guess. Save As to a new name always works.

## What works as it does locally

- Pins, groups, the strip, the Tabs pane, line numbers, highlighting (by
  the file's name and text), Go To, Find and Replace in the Tab and across
  the Session's Tabs, undo, multiple carets, the clipboard. Copy in a
  local Session and paste in a server's Session, and the reverse, work:
  the clipboard belongs to the Instance.
- Sleeping (stage 03): a server Tab sleeps and wakes with its working
  copy; waking needs no connection.
- **Changes made on the server by others.** The server Tab on screen is
  checked every 5 seconds (`REALPATH` and `LSTAT` of its file), and any
  server Tab when the user switches to it. No other server Tab is looked
  at. A monitor thread of its own does this, beside the one for the files
  of this computer, so that a slow server holds up no check here. What
  follows is what follows a change on disk today, with the server's name
  in place of "disk": `Changed on web1; refreshing`, `Refreshed from
  web1`, `File refresh failed: REASON`. A refresh that finds the same
  text, for example after a `touch`, says `The file on web1 has the same
  text`. A Tab with unsaved edits is not refreshed. It says `Changed on
  web1; local edits preserved`, and the save check catches the
  difference. A check that meets a lost Connection says nothing.
- **Moving Tabs between Sessions.** The rules of 0.4.0 stay. In addition:
  - a server Tab moves only to a Session on the same target:
    `notes.txt is on web1 and can only move to a Session on web1`;
  - a Tab of a file on this computer moves only to a local Session:
    `todo.txt is on this computer and cannot move to a Session on web1`;
  - untitled Tabs move to any Session;
  - HTTP(S) Tabs move to any Session, from the window that has the
    connection to the address. Until the first text is there, and while
    the Tab is being saved or exported, the move is refused with `Tab
    busy. Retry Move when ready.` The cached copy goes with the Tab,
    also one that is still being written. From another window the move
    is refused with `Cannot move a live stream`;
  - Tabs of piped input and followed files do not move: `Cannot move a
    live stream`, as in 0.4.0;
  - a group moves only when every Tab in it may; the text names the first
    Tab that may not. A group with an HTTP(S) Tab can move.
- **HTTP(S) Tabs in a server's Session** are fetched from this computer,
  never through the server: `http://localhost` there means this computer.
- **Export Retained Copy** in a server's Session writes to this computer, and
  to the server since [stage 10](10_server_search_and_follow.md).
- **Follow File** means this computer in every Session. In a server's
  Session its dialog has the first line `On this computer. The file is
  followed in a new local Session.` The follower opens in a new local
  Session. A file that can not be followed leaves no Session.

## Connections

- The first thing that needs a target in an Instance logs in; everything
  else on that target in the Instance shares the Connection. Two needs
  that come at the same time, such as the dialog and a save, share one
  login. A Connection that an Instance has stays as long as the profile
  has a Session on that target, also a Session that only another
  Instance shows. It ends when the last such Session is closed, or the
  Open Remote dialog closes without a Session using it, and when ede
  quits. An Instance never logs in for a Session that it does not use.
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
- **Settings that could not be read.** When `config.toml` has an error at the
  start, or the user did not wait for it, ede knows no ede target, and any name
  could be that of one. So no login is started at all, also not to a host of the
  ssh config: `config.toml has an error, so ede does not know its SSH targets.
  Correct it and choose Reload in Settings.` Once ede has read the file, a
  later error in it changes nothing: the last good values stay.
- When the server's key had changed and the user's options allowed the
  login (stage 06), the Session's name is followed by ` (key changed)` in
  the Sessions pane.

- **What shares a login:** the same name, typed user and typed port, and
  both ede targets or both not. An ede target that is gone and a plain host
  of the same name can be two machines. Which Tabs can move between two
  Sessions is still asked by the name, the user and the port alone, as the
  approved text says.
- A Connection that the dialog made is told as lost like any other, once a
  Session uses it.

## The SFTP client

- Version 3, written for ede in `src/ssh/sftp.rs`, synchronous, on the
  `ede-ssh` thread of the Connection. No new crate. The threads that want
  files ask through `src/ssh/files.rs` and wait there for the answers.
- Requests: `OPEN`, `CLOSE`, `READ`, `WRITE`, `LSTAT`, `STAT`, `FSTAT`,
  `FSETSTAT`, `OPENDIR`, `READDIR`, `REMOVE`, `RENAME`, `REALPATH`, and the
  extensions `posix-rename@openssh.com`, `fsync@openssh.com`,
  `statvfs@openssh.com`, `limits@openssh.com` when the server names them
  in its greeting. Stage 09 adds `MKDIR` and `RMDIR`.
- At most 64 requests in flight. Every answer must carry the number of a
  request in flight and a type that fits it.
- When the oldest request in flight has no answer, and no part of one, for
  60 seconds, the Connection is ended and counts as dropped (stage 08). With
  a drop time above 60 seconds the limit is the time after which `ssh` itself
  ends a silent connection, `ServerAliveInterval` times one more than
  `ServerAliveCountMax`, and 2 seconds.
  Answers to other requests do not count: a server must not be able to hold
  up a save by answering something else. A file transfer program that hangs
  while the connection itself still answers is not noticed by `ssh`.
- A file is closed only after every request about it that was asked before.
  A server can give the same handle to the next file, and a late `WRITE`
  would then go into that one.
- `ls`, `uname` and the test for commands have 30 seconds.
- A listing that sends 1,000 names in a row which no file can have is given
  up.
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
  made: an ede target, a host of the ssh config, or neither. It is
  written as a new record kind, `7`, so a
  Session on a target makes ede 0.4.x refuse the profile with `Unknown
  session record kind`, as approved. Kind `8`, for folders, comes in
  stage 09. Local Sessions are written as before. A record whose server
  name, user or port breaks the rules of an address is refused with
  `Invalid server session`.
- A named Tab in such a Session holds a path on the server. The audit
  requires it to be absolute.
- A save and a Save As on a server reserve their path in the catalog as
  local ones do. A reserved path is told apart by the server of its
  Session, so the same path on this computer or on another server is
  free.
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
| C6 | **Cut at every step.** For each step of Saving, the connection is ended at that step: the server's file is byte for byte the old or the new text, never anything else; the Tab keeps its edits; the leftover `.ede-save-` file is gone right after the next login, also when the Tab was closed before it; Save then succeeds (**until stage 08**, a cut at step 9 leaves the new text on the server, and the next Save is a conflict). A second program looks at the file all the time during 40 saves and never finds it missing or shorter than before: the cut at every step does not notice a swap that removes and then renames. The same for each step of Reading: the open fails cleanly and leaves no working file. |
| C7 | **Files ede does not replace.** With commands: a second hard link, a set-group-ID bit and an ACL (`setfacl` on the Linux CI runner, `chmod +a` on the macOS one, where the file also carries an extended attribute so that `@` hides the `+`) each refuse with their text and leave the file untouched. A file with only a `user.*` extended attribute is saved. Without commands: the hard link is refused; a file with an ACL is saved. **No usable answer:** a stand-in `ls` that prints nothing, prints a line of another form, or fails refuses the save with the "unable to check" text; so does a stand-in server whose listing lines have another form, and a folder of 50,001 entries on a file-transfer-only login. The parser is unit-tested on recorded lines of GNU, BusyBox, macOS and FreeBSD `ls` and of OpenSSH's listing. A path with blanks, single and double quotes, a backslash, `$( )`, a backquote and a line break reaches `ls` as one argument and runs nothing. |
| C8 | **Links.** Saving through a link replaces the file it leads to and keeps the link. A link that is redirected between open and save is a conflict, also when the file it used to lead to is unchanged, also when the file it leads to now looks the same (size, time, permissions), and also when it is redirected between steps 4 and 7 (fault hook). |
| C9 | **Names.** Names with bytes that are not UTF-8, blanks and a leading `-` open from the list and save back under the same bytes. On a server folder that ignores capital letters (macOS; elsewhere the test says that it was skipped), Save As to a name that differs only in capital letters from one that is there is refused as an existing name. |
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

Added when the stage was built:

- With the hosts of the ssh config never taken in, the test of step 1
  fails.
- With a press on `[Change]` lost when a list arrives, the tests of the
  slow list and of Change fail.

## For later stages

- Stage 08 queues Save, Open and the refresh check while a Connection is
  down, and resolves an uncertain save.
- Stage 09 adds Open Folder to both steps, record kind `8` and the home
  folder for `ssh://web1`.
- Stage 10 gives the step-2 dialog a Follow button and takes `--follow
  ssh://…`. Follow File of a server's Session already opens in a new
  local Session.
- Stage 11 replaces `Press Enter to connect` with the Reconnect button.

## Implementation notes and amendments

Each item says what the first text of this stage said, what is built, and
why. All of them are choices or findings of the implementation. **The
user has not seen them.** The body above is corrected and says what is
built.

No approved rule and no decision of the user is changed in its text.
One [approved rule](overview.md#approved-rules) reads differently from
what is built, and is named here for the user:

- "Files with ACLs, several hard links or special permissions are
  refused as locally, checked with a read-only command first." An ACL is
  not seen on a server whose `ls` is that of BusyBox and that has no
  `getfacl`, and a save there drops it.

Two other rules are built as approved:

- "Untitled Tabs and HTTP(S) Tabs can sit in, and move to, any Session."
  See [What works as it does locally](#what-works-as-it-does-locally).
- "Open, Open Remote and the dialogs that belong to them have one blank
  cell inside their left and right edges" (also decision 12). Open and
  the two steps of Open Remote have it. Save As, Save Copy to This
  Computer, Follow File and Export Retained Copy keep the edges of
  0.4.0. The user was told on 2026-12-24 that the rule is read with
  this scope.

### Opening

- **When a new Session is made.** The first text said: "A Session is
  created only when the file opens." Built: the Session is made once the
  server has said that the path leads to a regular file, and is taken
  back when the read fails or the Tab is closed while it loads. Why: a
  Tab needs a Session to load in, and the status line and the strip show
  the file while it comes.
- **No preview.** The first text said that the Tab loads "as an HTTP(S)
  Tab does", which shows the text that has arrived. Built: nothing of the
  text is shown before all of it is here. Why: the pieces of a file
  arrive in no certain order, and the file is checked as a whole when it
  is here.
- **A file that is no text is refused at its first piece.** The first
  text read the whole file and checked it then. Why: a file that is no
  text can be very long (`fetch` in
  [`src/document/server.rs`](../../../src/document/server.rs)).
- **Three files at a time** from one server. The first text had no
  number.
- **Errors of an open** have the words of a local open after `Open NAME
  on web1:`. The first text named the cases and no words.
- **A piece of a read** has up to 255 KiB when the server allows it. The
  first text said "the size the server allows".
- **`cat x | ede ssh://…` is allowed.** The first text did not have the
  case. **`--follow ssh://…` is refused** until stage 10; the first text
  did not have it either.
- **` @ ` in the name of a server's Session is refused.** The first text
  said that the tail "can not be typed into" the name, without a text.
- **`SERVER` follows the rules of Host**, not of a target's Name: an
  address has `:` in it.

### The dialogs

- **Hosts arrive after the targets**, with the line `Reading
  ~/.ssh/config…` when there is no target. The first text listed all at
  once. Why: reading the ssh config can take a while, and the dialog
  must open at once.
- **Escape while connecting only ends the login.** The first text said
  "Escape cancels".
- **Long reasons are shown whole**: up to 3 rows above the list in step
  1, over the empty list in step 2, under the "Not connected" line of a
  Tab. `No SSH servers yet…` wraps over two rows. The first text had
  one line for each. Why: `ssh` can have a lot to say, and the reason
  stands at the end.
- **Small windows.** A box that is too short drops the Server row, and
  `[Change]` moves to the buttons. A box of 40 columns or fewer has no
  padding. The first text had no small window.
- **Open has the padding too.** The first text asked for it in Open
  Remote only. Save As, Save Copy to This Computer, Follow File and
  Export Retained Copy keep the edges of 0.4.0 (`picker_padding` in
  [`src/ui.rs`](../../../src/ui.rs)).
- **The background of an error** goes from edge to edge and covers only
  the rows that its text needs. The first text did not say.
- **Tab goes from the list to Path, then to `[Change]`.** The first text
  did not give the order.
- **A held press on `[Cancel]` or `[Change]` works** when a list arrives
  meanwhile. Other presses that are held while the rows change are
  dropped, as before. Why: a listing of a server can take a while, and
  these two buttons have nothing to do with it.
- **`Showing N entries.` gives the real number.** The first text always
  said 50,000.
- **Listings are kept** for the last 4 folders while the dialog is open.
  The first text read a folder for every preview.
- **A file opens by its typed path** when a folder above it can not be
  listed. On this computer ede can not enter such a folder.
- **A path with `..` is kept as typed**, as locally. The first text did
  not say.
- **Step 2 logs in** when the Session's Connection is not there. The
  first text said "without a new login".

### Saving

- **`ls -lndeq` on a Mac server.** The first text had `ls -lden`. Why:
  `-q` keeps a line break in a name from looking like a line of an ACL.
- **The listing stops early.** On a file-transfer-only login the first
  text refused every file in a folder of more than 50,000 entries.
  Built: the reading stops at the file's line, and only a file whose
  line is not among the first 50,000 is refused
  ([`src/ssh/loss.rs`](../../../src/ssh/loss.rs)).
- **BusyBox.** Its `ls` shows no sign of an ACL. The first text did not
  know that. Such a file was saved, and lost its ACL. Now `getfacl` is
  asked, where there is one ([below](#from-the-final-checks)).
- **Other answers that are no answer:** a link count of 0, and any
  character after the permissions that ede does not know. The first
  text named `+`, `.`, `@` and none.
- **Commands without a usable answer** (stage 06) count like a login
  that allows only file transfer. The first text had two cases.
- **Step 9 also compares owner and group.** The first text gave no result
  for a file that is another one there.
- **One lock file for all servers of a profile.** The first text said
  so, but not what follows. A server that stops answering at step 8
  holds up the last steps of saves to other servers, in other Instances
  with the same profile, for at most 60 seconds, or for the 10 minutes
  of steps 7 to 9 while the text of a large file is read once more over a slow
  line (stage 12). It
  never holds up a save on this computer. Known and left as it is. Why: a lock for each
  server would need to know when two names lead to the same computer.
- **Save As of an HTTP(S) Tab** in a server's Session says `Saved
  saved.txt to web1`. The first text gave no words, and the words of
  0.4.0 spoke of a local copy.
- **The paths of unfinished files** are kept for each server by the
  Instance, not by the Connection, which is gone by then.
- **A save on a server reserves its path in the catalog** like a local
  one. Paths are told apart by the server of the Session. The first
  text did not say.
- **Save Copy to This Computer is disabled** in a local Session's menu,
  with a line that says why. The first text said "only in a server's
  Session".
- **New command id `save_copy`.**

### After the reviews

Two reviews of `0708fe0` by readers who had not written the code, and a
third of what was changed after them. What they found, and what changed in
the rules:

- **A file is closed behind its requests.** Closing a file that was given up
  could overtake a `WRITE` about it that still waited. The server then gave
  the handle to the next file, which got that `WRITE`. The first text did
  not say anything about the order (`ask_all` in
  [`src/ssh/sftp.rs`](../../../src/ssh/sftp.rs)).
- **60 seconds for the oldest request.** The first text ended a Connection
  when "no byte arrives". A server that answers something else kept a save,
  and the lock, waiting for ever. For the same reason steps 7 to 9 have 10
  minutes together, and a save that is given up has 5 more seconds.
- **The mode is looked at before the text is written.** A server can ignore
  the mode of `OPEN`; the private text was open to others until step 5.
- **The folder's ACL.** A new file can get an ACL from its folder, which the
  old file did not have. That gave others access to the text. Such a save is
  refused.
- **The text is compared once more at step 7** when the old file is as young
  as the save, and at step 9 when the time is another one. A second change
  in one second left no sign.
- **A file that is another one at step 9 is an uncertain save**, not a
  conflict: the swap has happened. The first build said conflict.
- **What shares a login** also asks whether the name is an ede target. After
  a target was deleted, its Session could use the login of a host of the
  same name.
- **A login no longer removes a file that is being written.** The list of
  unfinished files held those of running saves too; a second login to the
  same server removed them.
- **Save As and Quit about a Tab of another Session** showed the computer of
  the Session on screen, and wrote to the one of the Tab.
- **An address stays in the dialog until its file is found**, and the login
  ends with another choice. In the first build the dialog closed at Enter.
  The file came when the login was through, took the focus, and got what was
  typed at that moment.
- **Files of a launch** come into the Session that was made for them, also
  when another one is on screen, and do not take the focus from unsaved
  changes. One that was open once stays when a later login fails.
- **A login that nothing needs ends** also when no file was opened, and when
  another window closes the last Session on that server. A Connection that
  the dialog made is told when it is lost.
- **Limits** for `ls`, `uname`, the test for commands, and for a listing of
  names that can not be.

Known, and left:

- On a server that ignores the mode of `OPEN`, somebody who opens the new
  file before ede sets 0600 can read the text that is written into it. That
  takes the name of 8 random digits and the time of one answer. OpenSSH does
  not ignore the mode.
- Some servers let the plain `RENAME` take the place of a file that is there
  (OpenSSH does not). ede asks with `LSTAT` just before, so only a name that
  appears in that moment is lost.
- The Tabs that can move between two Sessions are still told by name, user
  and port alone (C13).

### What works as it does locally

- **A second monitor thread** looks after the files of servers
  ([`src/editor/refresh.rs`](../../../src/editor/refresh.rs)). The first
  text did not say who checks. Why: a slow server must hold up no check
  of a file on this computer. Only the Tab on screen is looked at.
- **The check asks `REALPATH` and `LSTAT`**, not `LSTAT` alone, so that
  a link that moved is seen.
- **More texts:** `The file on web1 has the same text` for a refresh
  that finds the same text, `Changed on web1; local edits preserved`
  for a Tab with edits, `Refreshed from web1`.
- **HTTP(S) Tabs move to any Session.** 0.4.0 refused the move with
  `Cannot move a live stream`. Stage 07 allows it, as the approved rule
  says. Built with limits that the first text did not have: only the
  window that has the connection moves the Tab, and a Tab without its
  first text, or one that is being saved, answers `Tab busy. Retry Move
  when ready.` The cached copy is found by the Tab, not by its place,
  so that it goes along
  ([`remote_cache.rs`](../../../src/editor/shared/remote_cache.rs)).
- **Follow File in a server's Session** opens the follower in a new
  local Session, with its first line. The first text left this to stage
  10. Why here: a followed file of this computer in a server's Session
  would break the rule that a Session has the files of one computer.
  **Export Retained Copy** writes to this computer, and to the server since
  stage 10.

### Connections

- **Two needs at the same time share one login**
  ([`src/ssh/connections.rs`](../../../src/ssh/connections.rs)). The
  first text spoke of "the first thing that needs a target".
- **A Connection stays as long as the profile has a Session on that
  server**, also one that only another Instance shows. The first text
  said "the last Session on the target". Why: an Instance learns of the
  Sessions from the catalog, which the Instances share.
- **`(key changed)`** is shown in the Sessions pane, as the first text
  said.

### Code

- **More files** than the first text named: `files.rs`, `loss.rs`,
  `address.rs` and `connections.rs` in `src/ssh/`,
  `src/document/server.rs`, `src/editor/servers.rs`,
  `src/app/open_remote.rs`, `src/app/servers.rs`,
  `src/ui/open_remote.rs`, `src/picker/place.rs`,
  `src/runtime/server_files.rs` (tests of the dialogs) and
  `src/recovery/catalog/registry/ede_0_4/records.rs` (the frozen
  decoder of 0.4.0).

### Checks

- **C6.** The cut at every step did not notice a swap made as
  remove-then-rename. `a_file_is_never_missing_during_a_save` watches
  the file during 40 saves. After a cut at step 9 the next Save is a
  conflict until stage 08.
- **C8.** The test leads the link to a file that looks the same (size,
  time, permissions). Before, it passed without the `REALPATH`
  comparison.
- **C9.** The case of capital letters is made only on a folder that
  ignores them (macOS). Elsewhere the test says that it was skipped.
- **C11** uses the real file transfer program with the request refused
  (`internal-sftp -P posix-rename`), not a stand-in.
- **C12** allows 7 seconds, not 6. That no other Tab is asked about is
  seen in the list of what is watched, not by counting requests.
- **Mutations.** Two were added: the hosts of the ssh config never
  taken in, and a press on `[Change]` lost when a list arrives.

### From the final checks

[Stage 12](12_final_checks.md) corrected these:

- **`fsync` has ten times the limit of another request,** 10 minutes at first.
  The disk of a server can take more than 60 seconds for a large file. The first
  text ended the Connection then, and the save began again, for ever.
- **A save that a silent server cuts off twice is given up** with `Save failed:
  web1 stopped answering twice. Your edits are still in this Tab.` The saves of
  other Tabs go first after the first time. A drop of the network does not count.
  - A save that was cut off at the swap is not given up before ede knows what became
    of it, because only the server can say which text the file has. After the second
    time the next try only looks. With the new text there, the file is saved. Without
    it, the save is given up, and the Tab is as it was before the save.
  - What the user saved behind a Save As that is given up was meant for its new name,
    so it ends with it and does not go into the old file. Another Save As behind it
    still has its turn.
  - An export to the server (**Export Retained Copy**, the Save As of an HTTP(S) Tab)
    has the same end.
- **A save that was cut off and then given up** can have arrived, and nobody knows. The
  user gives it up with Discard, and the Tab stays open when they cancel the Quit after
  that. Its next Save found ede's own text on the server and took it for a change by
  somebody else. Now that Save looks for the text first, as after a reconnect, and then
  saves.
  - The look is a part of that Save. It sends nothing and says nothing. A server that
    stops answering twice ends it like any other save, and the Save after that looks
    again. So does the one after a save that could not begin.
  - ede knows the text only as long as the document is open. So the Tab does not sleep
    until the look.
  - Until then nothing of it runs or waits. So **Close Session** asks about the Tab like
    about any other with unsaved changes. It was refused before, with `Finish saving NAME
    in this window first.`
  - An **Overwrite** that was cut off and then given up is not looked for. The next Save
    warns that the file changed, and offers **Overwrite** again.
- **An export whose end nobody knows is not done.** The user can give it up with Escape,
  or by closing the Tab, while the server is away after a cut at the swap or does not
  answer to the last step. The HTTP(S) Tab then became the Tab of a file that was perhaps
  not there, and the text of the page was gone. Now it stays the Tab of the page, and the
  status row says `It is not known whether NAME is on SERVER:` and the reason. It is the
  same when another file has that name right after the swap. When ede finds one only after
  a reconnect, the save is a conflict, and the Tab stays that of the page as well.
- **A server whose commands see other folders than its file transfer,** as some
  storage devices have it. Every save over a file was refused there.
- **File flags of a Mac server** were lost without a word.
- **The Tab of a file knows it under another spelling.** On a Mac, `README.md`
  and `readme.MD` are one file. See [stage 09](09_server_folders.md#from-the-final-checks).
- **An address typed as the Path** of a server's file list opens that address.
- **A path of the server has fewer than 4,096 bytes and a name at most 1,024.**
  There was no bound.
- **When another Tab is shown,** the look at the server's file and the reading of
  its new text end, so that a server that does not answer does not hold up those
  of others.
- **Names that come after the end of a listing count.** ede asks for several parts of a
  list at once, and a server may answer them in another order. A part that came after
  the answer "no more" was dropped. In a folder with two spellings of a name (`a` and
  `A`), ede could then take one file for the other.
- **A text that is found at another place has not arrived.** After a cut at the swap ede
  looks whether the file has the new text. The path can be a link that somebody has set
  to another file with the same text meanwhile. The save was then taken for done, though
  the file that it was for had the old text. Now the path has to lead to the same file.
  After a rename in the path in ede nobody knows the new place at first. The save notes
  where it has found the file, and the look goes by that. Only when the rename comes
  after the cut, and somebody sets the link to another file with the same text besides,
  ede takes the save for done.
- **Save As checks its place once more** just before the new file gets its name, and
  after that. Its folder can be a link that somebody changes while the text is on its
  way. Then the save is a conflict, and the Tab keeps its unsaved changes.
- **Save As waits for the backup of its text**, as Save does
  ([stage 11b](11b_unsaved_edits_after_a_crash.md#from-the-final-checks)).
- **A second name or an access list that the old file gets during the save** is noticed:
  step 7 asks for them once more. This costs one more command for each save. A name
  that is made while a long text is compared counts as well, so the question comes after
  the text. While a search has the only command that a server allows, the save waits for
  its turn without the lock.
- **The commands of a save have 30 seconds to begin,** not 10
  ([stage 06](06_logging_in.md#from-the-final-checks)).

From the full review:

- **An access list is seen on a slow login, too.** When the first command of a login took
  more than 10 seconds, as with a slow `.bashrc`, the whole Connection counted as one for
  file transfer only, where nothing shows an ACL. A save then dropped it, and the group
  of the file got the most that the list allowed anybody. So did one on a server with
  the `ls` of BusyBox. Now a save asks such a login again and waits longer, and it asks
  `getfacl` beside BusyBox. What a folder gives to new files is seen in the same way.
  One command asks for everything. Before, each save had up to five.
- **Save Copy to This Computer for a Tab that another window has closed** meanwhile says `The
  Tab has been closed, so nothing was saved`. That the Tab was gone had been taken for the
  end of the storage, which ends the editor's thread, and the window took no key any more,
  not even Quit. Now only the end of the storage ends that thread, and ede notices when it
  has ended by itself: it gives the terminal back and says so. That had been meant before,
  but ede asked for a mark that is always set by then.
- **With an error in `config.toml` no name is taken for another computer.** ede started
  with its own values then, which have no target, and gave the name of an ede target to
  `ssh` as a plain host name. Where a computer of that name exists, ede logged in there, and
  `ede ssh://web1/FILE` showed and saved the file of the wrong one.

## Validation record

Status: implemented on `stage/server_files` at `0.5.0-dev.7`, based on
`9ec6e2c` of `feat/ssh-and-unlimited-tabs`. This text was compared with
the code at `f2fa22a`; what the reviews changed was added after that.

The checks ran on Linux with OpenSSH_9.6p1, and all tests also on GitHub's
Linux and Mac, which have newer ones. There a Mac is the server of its own
tests: `ls -lndeq`, an ACL beside an extended attribute, and a folder that
ignores capital letters. The results and the planted faults are the
implementer's. For this record the text was compared with
the code and the tests were read, not run again.

### Tests for each check

"document" is `mod tests` of
[`src/document/server.rs`](../../../src/document/server.rs). "files",
"sftp", "loss", "address", "command", "connect" and "connections" are
`mod tests` of the files of that name in `src/ssh/`. "editor" is
[`src/editor/servers/tests.rs`](../../../src/editor/servers/tests.rs),
"dialogs" is
[`src/runtime/server_files.rs`](../../../src/runtime/server_files.rs),
"catalog" is
[`src/recovery/catalog/registry/server_tests.rs`](../../../src/recovery/catalog/registry/server_tests.rs),
"terminal" is [`tests/terminal/ssh.rs`](../../../tests/terminal/ssh.rs).
Tests that need the real `ssh` or `sshd` are skipped where there is
none. The server of a test is this computer.

| Check | Tests, and what has none |
| --- | --- |
| C1 | document: `a_file_comes_and_goes_with_every_byte` (0 bytes, 1 byte, 64 KiB ± 1, about 3 MB, a byte-order mark, CRLF, the permissions, nothing left), `a_save_is_the_start_of_the_next`. files: `files_of_every_size_arrive_whole` (up to 20 MB). editor: `a_file_of_a_server_opens_and_is_saved_there`. dialogs: `open_remote_opens_a_file_that_is_saved_there` (step 1, step 2), `open_remote_takes_an_address`. The ignored `how_long_files_take` opens and saves a file of 64 MiB five times and compares every byte; it was run by hand. |
| C2 | connections: `without_the_settings_no_name_starts_ssh`. dialogs: `with_an_error_in_the_settings_no_name_is_taken_for_another_computer`. `values_that_were_never_read_are_known_as_such` (`src/settings/service.rs`). editor: `a_file_of_a_server_opens_and_is_saved_there` (a new Session, then a Tab in it, and the open file gets the focus, also by a link to it), `a_file_that_does_not_open_leaves_no_session`, `a_login_that_fails_leaves_no_session`, `closing_a_tab_that_loads_cancels_it`, `a_file_on_another_server_opens_in_a_session_of_its_own` (a new Session each time, one login for the other server), `a_local_file_opens_in_a_new_local_session` (also Follow File, and a file that can not be followed leaves no Session). dialogs: `a_login_for_the_dialog` (a login that is given up, also by another choice), `an_address_whose_file_is_looked_for` (the dialog stays, and the login ends with it), `open_in_a_session_on_a_server`. editor: `a_file_here_with_the_same_path_is_another_one` (a rename and a delete on this computer). An HTTP(S) address in a server's Session: `a_launch_with_the_files_of_a_server` at launch, `a_page_in_a_session_on_a_server` typed in the dialog. |
| C3 | address: `an_address_is_taken_as_it_is_typed`, `what_is_wrong_with_an_address_is_said`. dialogs: `open_remote_takes_an_address`, `open_remote_with_http_turned_off`. connect: `the_user_and_the_port_are_arguments_only_when_typed` (`-l` and `-p`). connections: `what_was_typed_tells_servers_apart` logs in with and without them. |
| C4 | `startup_takes_the_files_of_one_server` ([`src/lib.rs`](../../../src/lib.rs): the three refused mixes, a bad address, an address without a path, `--follow`). dialogs: `a_launch_with_the_files_of_a_server` (two files and an HTTP address, one login). terminal: `ssh_addresses_open_at_launch`. No `ssh` without an address: editor: `a_session_that_comes_back_waits_for_the_user`; dialogs: `a_tab_that_is_not_connected`. editor: `files_that_come_late_do_not_disturb`, `a_file_of_a_launch_stays_without_a_connection`. **Without a test:** piped input together with an address. |
| C5 | document: `a_file_that_changed_is_a_conflict` (seven changes, among them the same size at the same time), `a_change_that_leaves_no_sign_is_a_conflict` (the same during the save), `a_change_in_the_same_second_refuses_the_save` (also while the server is asked about other names, and in a part that was compared already), `a_change_shows_in_the_time_after_some_seconds` and `a_long_text_is_not_compared_for_ever` (when the text is compared once more and when not), `the_last_look_tells_what_is_there` (step 9). editor: `a_file_that_changed_on_the_server_is_a_conflict` (the choices). |
| C6 | document: `a_save_can_be_cut_at_every_step`, `a_file_is_never_missing_during_a_save`, `a_swap_without_an_answer_is_uncertain`, `a_save_that_fails_leaves_nothing`, `an_open_can_be_cut_at_every_step`, `a_save_ends_with_the_service`, `a_fetched_file_that_nobody_wants_goes`. `a_save_that_is_given_up_ends_in_the_swap`, `a_link_that_moved_does_not_end_a_save_that_was_cut_off`, `a_save_that_was_cut_off_is_found_after_a_rename`, `a_link_that_moved_after_a_rename_does_not_end_a_save`, `an_export_is_not_tried_for_ever`, `the_last_steps_of_a_save_have_an_end`, `an_export_that_is_given_up_can_be_there`, `the_next_try_of_a_save_as_ends_its_note`, `a_save_does_not_bring_an_older_name_back`. editor: `a_save_that_did_not_arrive_is_not_tried_for_ever`, `a_save_without_an_answer_to_its_last_step_has_an_end`, `a_tab_is_as_it_was_after_a_save_that_is_given_up`, `a_save_behind_a_save_as_that_is_given_up_ends_with_it`, `a_save_as_behind_one_that_is_given_up_has_its_turn`. After a save that was given up ([`given_up.rs`](../../../src/editor/servers/tests/given_up.rs) beside it): `a_save_that_is_given_up_is_no_change_by_others`, `what_is_saved_after_a_save_that_was_given_up_arrives` (without the edit, twice while the server is away, at a close), `a_change_after_a_save_that_was_given_up_is_seen`, `the_save_after_one_that_was_given_up_can_be_cut_off` (at five steps, and given up again), `a_text_that_was_given_up_is_not_sent`, `a_text_that_was_given_up_is_known_until_the_next_save`, `a_session_with_a_save_that_was_given_up_can_be_closed`, `nothing_is_said_about_a_save_that_was_given_up`, `a_look_without_an_answer_has_an_end`, `a_save_that_fails_before_it_looks_forgets_nothing`, `a_save_that_is_given_up_while_it_looks_forgets_nothing`, `a_save_that_is_given_up_right_after_the_look_is_not_written`, `a_save_that_was_given_up_is_known_under_another_name`, `a_save_that_was_given_up_is_known_after_a_crash`, `an_overwrite_that_was_given_up_is_asked_about_again`. exports ([`exports.rs`](../../../src/editor/servers/tests/exports.rs) beside it): `a_page_stays_when_nobody_knows_whether_it_is_saved`, `a_close_during_the_save_of_a_page_does_not_end_it`. files: `an_unfinished_file_is_removed_at_the_next_login` (without a Tab), `a_login_leaves_a_file_alone_that_is_being_written`, `an_unfinished_file_is_closed_before_it_is_removed`, `stopping_and_ending_leave_nobody_waiting`. |
| C7 | document: `a_file_that_would_lose_something_is_not_replaced` (a second hard link, the set-user-ID bit, the set-group-ID bit and both together, with and without commands; an ACL on Linux), `no_clear_answer_about_a_file_refuses_the_save`, `an_extended_attribute_is_not_looked_at` (Linux), `a_new_file_takes_no_access_list_from_its_folder` and `an_access_list_counts_on_a_slow_login_and_with_busybox` (Linux), `a_private_text_stays_private`, `a_file_keeps_its_owner_and_group` (as root). During the save: `another_name_that_is_made_during_the_save_refuses_it`, `a_name_that_is_made_while_the_text_is_compared_refuses_the_save`, `a_change_is_said_before_a_loss`, `a_save_waits_for_a_server_that_got_slow`. loss: `the_start_of_a_line_is_read` (lines of GNU, BusyBox, macOS and FreeBSD, and of OpenSSH's listing), `an_access_list_is_seen`, `an_access_list_is_seen_on_a_slow_login`, `an_access_list_is_seen_with_busybox` (Linux), `a_shell_with_other_files_says_nothing_about_a_file`, `a_second_name_is_seen_with_and_without_commands`, `an_access_list_of_a_real_file_is_seen_by_commands_only` (on macOS with two extended attributes), `an_answer_of_another_form_is_no_answer`, `a_path_is_only_a_path`. command: `a_word_is_quoted_for_the_shell`. **Without a test:** a folder of 50,001 entries on a file-transfer-only login; a server whose listing lines have another form (only the parser sees such lines); the sticky bit; a real BusyBox. The macOS cases run only on a Mac (GitHub's). |
| C8 | document: `a_link_stays_and_a_link_that_moved_is_a_conflict`. |
| C9 | document: `a_file_keeps_its_name` (a leading `-`, blanks, a quote, a line break, `%20?#`, and on Linux bytes that are not UTF-8), `a_save_to_a_new_name_takes_no_other_file` (capital letters, or skipped). files: `a_folder_lists_its_names_and_nothing_else`. dialogs: `a_folder_of_a_server_in_pages` (a name that is no text, from the list). **Without a test on Linux:** the case of capital letters. |
| C10 | document: `a_save_to_a_new_name_takes_no_other_file` (also a name that appears during the save), `a_name_that_is_taken_during_a_save_as_stays`, `a_new_file_is_where_the_user_said` (a folder that is a link and leads elsewhere by then). files: `a_new_file_takes_no_name_that_is_there`. editor: `save_as_makes_a_file_on_the_server` (a server Tab and an untitled Tab), `save_copy_writes_a_file_here`. dialogs: `save_as_on_a_server`, `a_file_of_another_session_is_saved_on_its_computer`, `a_copy_on_this_computer`, `a_page_in_a_session_on_a_server` (Save As of an HTTP(S) Tab, `Saved saved.txt to web1`, and a Save after it). |
| C11 | document: `a_server_without_a_swap_in_one_step_keeps_its_file`. files: `a_server_that_can_do_less_says_so`. sftp: `the_greeting_tells_what_a_server_can_do`. |
| C12 | editor: `a_change_on_the_server_reaches_the_tab_on_screen` (within 7 seconds; only the Tab on screen is among the watched files; a Tab with edits keeps them). document: `a_changed_file_is_read_again`. |
| C13 | editor: `tabs_move_between_sessions_of_one_server` (one Tab, several, a group). catalog: `a_file_moves_only_within_its_computer`, `a_group_with_a_file_stays_with_its_computer`. address: `servers_are_the_same_by_what_was_typed`. `an_address_moves_to_another_session` ([`src/editor/polling.rs`](../../../src/editor/polling.rs): an HTTP(S) Tab is refused as busy before its first text, then moves and comes back with its text, its checks and its cached copy, also after a restart). editor: `an_address_moves_to_a_session_on_a_server` (to a server's Session and back, with its group and by itself, and the refusal in a window that does not have the connection). |
| C14 | connections: `a_server_has_one_connection_until_nobody_needs_it`, `what_was_typed_tells_servers_apart`, `a_target_that_is_gone_takes_no_connection_of_another`. A lost one is told: editor: `the_end_of_a_login_of_the_dialog_is_told`; dialogs: `a_connection_of_the_dialog_that_is_lost`. editor: `a_session_that_another_window_closes_ends_the_connection`, `the_last_session_ends_the_connection` (one login for two Sessions; the server has one connection less within 5 seconds after the last one closed), `another_instance_has_its_own_connection` (two logins; the second Instance saves after the first one quit, without a new login). **Without a test:** that a Connection stays for a Session that only another Instance shows. |
| C15 | files: `a_server_that_answers_nonsense_is_left` (300 KiB, an unknown number, a wrong type), `a_server_that_answers_nothing_is_left` (0.3 seconds for the 60), `the_words_of_a_server_are_made_safe`, `files_of_every_size_arrive_whole` (a size that is not the size that is there). sftp: `an_answer_that_does_not_fit_is_not_understood`, `the_answer_is_told_from_text`, `answers_come_back_in_any_order_and_in_pieces`, `a_limited_number_waits_at_a_time`, `a_file_is_closed_behind_what_was_asked_about_it`, `only_the_oldest_request_tells_that_a_server_is_silent`. document: `a_file_that_changes_while_it_is_read_is_read_again`, `a_big_file_that_is_no_text_is_refused_soon`, `only_a_text_that_can_be_read_opens`. files: `a_name_stays_in_its_folder` (an empty name, `.`, `..`, `../x`, a name with `/` or a NUL), `a_listing_stays_in_its_folder_and_has_an_end` (a stand-in server that sends such names, without an end). command: `a_short_command_without_an_end_gives_no_answer`. **Without a test:** that nothing is written outside the `work` folder. |
| C16 | `a_sleep_changes_nothing_in_a_file_of_a_server` ([`src/editor/session/rest/tests.rs`](../../../src/editor/session/rest/tests.rs): a sleep after every step, with carets, Replace All, undo, a change on the server and a save). editor: `replace_all_changes_the_files_of_a_server`, a group in `tabs_move_between_sessions_of_one_server`. dialogs: `text_is_copied_between_computers` (both ways, and a pin). terminal: `ssh_addresses_open_at_launch` (highlighting). **Without a test of a server Tab:** Go To, Find across the Session without Replace. |
| C17 | `server_sessions_round_trip`, `a_server_session_without_a_usable_server_is_refused` ([`src/recovery/catalog/codec.rs`](../../../src/recovery/catalog/codec.rs)). catalog: `a_session_shows_its_server_after_its_name`, `ede_0_4_refuses_a_server_session`, `a_relative_path_is_refused`, `a_local_session_is_written_as_before`, `a_change_here_leaves_the_same_path_there_alone`. address: `a_target_that_is_gone_gives_nothing_to_log_in_to`. connections: `a_target_that_is_gone_starts_no_ssh` (also the plain host name). dialogs: `a_session_whose_target_is_gone`. **Without a test of this stage:** the whole catalog at rest in the 0.4.x form; the test looks at the kind of one record, and the form at rest is [stage 02](02_saved_tab_list.md#validation-record)'s. |
| C18 | dialogs: `open_remote_lists_the_servers` (100, 60 and 40 columns), `open_remote_without_servers_asks_for_an_address`, `open_remote_takes_an_address`, `open_remote_with_http_turned_off`, `a_path_on_a_server`, `change_goes_back_to_the_servers`, `a_login_for_the_dialog`, `a_list_that_is_slow` (`Reading…`), `a_folder_that_is_not_there_any_more`, `a_folder_with_very_many_files`, `save_as_on_a_server`, `a_copy_on_this_computer`, `open_in_a_session_on_a_server`, `the_files_of_a_server_in_a_small_window`, `a_folder_of_a_server_in_pages`, `save_copy_in_the_menu`. Open's padding and the background of an error: `picker_layout_has_message_row_rule_and_right_aligned_buttons`, `picker_messages_style_errors_and_notes` ([`src/ui.rs`](../../../src/ui.rs)). **Without a test:** that the background of an error of several rows ends with its text. |
| C19 | terminal: `ssh_server_file_is_opened_from_the_menu_and_saved`, `ssh_addresses_open_at_launch`. |
| Until a later stage | editor: `a_session_that_comes_back_waits_for_the_user`, `a_save_connects_again`. dialogs: `a_tab_that_is_not_connected`, `a_server_whose_key_changed`. |
| The lock | document: `two_instances_do_not_save_over_each_other`, `a_server_that_waits_holds_up_nothing_else`, `a_save_that_waits_for_a_search_holds_up_no_other`. editor: `a_save_here_does_not_wait_for_a_server`. **Without a test:** two servers in one profile, where a server that stops answering at step 8 holds up the last steps of a save to the other for at most 60 seconds, or 10 minutes with a slow line (known and left, see the notes). In the test each server has a profile, and so a lock file, of its own. |
| Speed | document: `how_long_files_take`, ignored in ordinary runs. |
| Regression | The tests of Open Remote File of 0.4.0 run under the new name in [`tests/terminal.rs`](../../../tests/terminal.rs) and `src/app.rs`. |

Also without a test: the text `Insufficient disk space on web1`; Export
Retained Copy in a server's Session; a Tab's saved view in a server's
Session.

### Planted faults

Run on 2026-12-26. Each fault was noticed by the tests named.

| Fault | Tests that failed |
| --- | --- |
| The byte-for-byte comparison of step 1 removed | `a_file_that_changed_is_a_conflict` |
| Step 7 removed | `a_change_during_the_save_is_a_conflict`, `a_link_stays_and_a_link_that_moved_is_a_conflict`, `two_instances_do_not_save_over_each_other` |
| The `REALPATH` comparison removed | `a_link_stays_and_a_link_that_moved_is_a_conflict`, after the test was corrected (C8 above) |
| No usable answer treated as "save" | `no_clear_answer_about_a_file_refuses_the_save` |
| The lock removed | `two_instances_do_not_save_over_each_other` |
| The profile's file-save lock used in its place | `a_server_that_waits_holds_up_nothing_else` |
| The check for a deleted target removed | `a_target_that_is_gone_gives_nothing_to_log_in_to`, `a_session_whose_target_is_gone` |
| The swap as remove-then-rename | `a_file_is_never_missing_during_a_save` |
| The single-quote rule removed | `a_word_is_quoted_for_the_shell`, `a_command_gives_its_output_and_status` |
| The request number of an answer not checked | `a_server_that_answers_nonsense_is_left`, `an_answer_that_does_not_fit_is_not_understood` |
| Same target reduced to the name | `servers_are_the_same_by_what_was_typed`, `tabs_move_between_sessions_of_one_server` |
| The hosts of the ssh config never taken in | `open_remote_lists_the_servers` |
| A press on `[Change]` lost when a list arrives | `a_list_that_is_slow`, `change_goes_back_to_the_servers` |

After the reviews, in the code that they changed:

| Fault | Tests that failed |
| --- | --- |
| A file closed before the requests about it | `a_file_is_closed_behind_what_was_asked_about_it` |
| The 60 seconds start again with every answer | `only_the_oldest_request_tells_that_a_server_is_silent` |
| The folder's ACL not looked for | `a_new_file_takes_no_access_list_from_its_folder` |
| The mode not looked at after `OPEN` | `a_private_text_stays_private` |
| The text not compared at step 7 | `a_change_that_leaves_no_sign_is_a_conflict` |
| The text not compared at step 9 | `the_last_look_tells_what_is_there` |
| The size of the new file not compared | `a_new_file_that_lost_a_part_does_not_replace_anything` |
| The Connection not ended after a save that was given up | `a_save_that_is_given_up_ends_in_the_swap` |
| The new file removed while it is open | `an_unfinished_file_is_closed_before_it_is_removed` |
| A login shared with a target that is gone | `a_target_that_is_gone_takes_no_connection_of_another` |
| Save As with the computer of the Session on screen | `a_file_of_another_session_is_saved_on_its_computer` |
| Another choice does not end the login | `a_login_for_the_dialog`, `an_address_whose_file_is_looked_for` |
| The login goes on when it was given up | `a_login_for_the_dialog` |
| Files of a launch always take the focus | `files_that_come_late_do_not_disturb` |
| A launch's file goes away when a later login fails | `a_file_of_a_launch_stays_without_a_connection` |
| A login that nothing needs stays | `a_file_that_does_not_open_leaves_no_session`, `a_login_that_fails_leaves_no_session`, `the_last_session_ends_the_connection` |
| The same after another window closed the Session | `a_session_that_another_window_closes_ends_the_connection` |
| The end of the dialog's login not told | `the_end_of_a_login_of_the_dialog_is_told`, `a_connection_of_the_dialog_that_is_lost` |
| A rename or delete here also for a server's file | `a_file_here_with_the_same_path_is_another_one` |

### Speed

Recorded, not gated. Release build, median of 5 runs, OpenSSH 9.6p1 as
the server on the same Linux machine with 4 cores (`how_long_files_take`,
ignored in ordinary runs):

| File | Open | Save |
| --- | --- | --- |
| 1 MiB | 4 ms | 23 ms |
| 64 MiB | 137 ms | 306 ms |

The save includes the full read of the server's file before it.

### Regression

All tests, with 256 open files allowed (`ulimit -Sn 256`), after the last
change of the code: 2,149 passed, none failed, 33 are ignored in ordinary
runs. 1,828 of them are unit tests, 223 use a terminal.

Clippy is clean for Linux and for the macOS target.

The new unit tests ran six times side by side without a failure, and those
that came after the reviews did so again. The 8
terminal tests with `ssh` in their name (the 7 of `tests/terminal/ssh.rs`
and `settings_ssh_target_is_there_after_a_restart`) ran 20 times beside
four busy loops without a failure. Both also ran as an ordinary user.

### Not run

- A server with BusyBox, and a Mac as the server of another computer.
- The planted faults and the runs side by side on a Mac.
- The parts marked "Without a test" above.
- The live checks of [stage 12](12_final_checks.md) in real terminals
  against real servers.
