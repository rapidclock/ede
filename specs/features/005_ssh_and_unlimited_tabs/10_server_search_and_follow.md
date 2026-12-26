# 10 — Folder search on the server, and Follow Remote File

Stage version `0.5.0-dev.10`. Base `feat/ssh-and-unlimited-tabs` with stage 09
merged. Implementation branch `stage/server_search_and_follow`.

## Outcome

Find with the scope **Current session** searches a server's folder as it
searches a local one: the open Tabs, then the folder's files that are not
open. The server's own `find` and `grep` pick the files that can hold a
match, and ede reads only those. A login that allows only file transfer is
searched by reading the files. **Follow Remote File…** follows a growing
file on a server.

This replaces the "Until stage 10" text of stage 09. Nothing is installed
on the server.

## Folder search

### What stays as it is

The form, the options, the results list, Previous and Next, the Summary,
Replace All with its confirmation and counts, and the rule that nothing is
written until the user saves. Open Tabs are searched on their text in ede,
unsaved edits included. A match is decided by ede's own matcher in every
case, so a result on a server is found by the same rules as locally.

The same files are left out: anything named `.git`, files over 16 MiB,
binary files, files that are not UTF-8 text and, while **Show hidden
files** is off, hidden files.

Two differences from a local folder search remain, and the README names
them:

- **Links.** The server's `find` follows a chain of links of any length;
  the local walk stops after three. A file that can only be reached
  through a longer chain is found on a server and not locally.
- **Which files were read.** The Summary's counts of files left out cover
  the files ede read, not the files the server's `grep` passed over.

### How the files are picked

1. **Capabilities.** Once per Connection ede runs one command that tells
   it whether the login allows commands, whether `find` and `grep` exist,
   and whether `grep --null` works. A login without them uses [reading the
   files](#reading-the-files).
2. **The command.** It runs in the form of [stage
   06](06_logging_in.md#commands-on-the-server), which is what lets
   Cancel end it. The folder and the query are written into it inside
   single quotes by the one quoting function (`quoted` in
   `src/ssh/command.rs`, there since stage 06 and used by stage 07).
   `COMMAND` is:

   ```sh
   ( LC_ALL=C; export LC_ALL
     cd -- 'FOLDER' || exit 3
     exec find -L . \( -name .git -o -name '.*' ! -name . \) -prune -o \
       -type f ! -size +32768 \
       -exec grep --null -l -F -e 'QUERY' -- {} + )
   ```

   - With **Show hidden files** on, the `-name '.*'` part is left out.
   - `-size +32768` leaves out files over 16 MiB.
   - The command only names files. It prints each name followed by a NUL;
     without `grep --null`, followed by a line break (a file whose name
     holds a line break is then not found, and the README says so).
3. **Match case off.** `grep` gets `-i`, which in this setting folds the
   letters A to Z only. ede's matcher folds by Unicode. So that no file is
   missed:
   - a query of ASCII characters also asks for every file that holds one
     of the letters Unicode folds onto an ASCII letter, with further `-e`
     arguments. For ede's matcher these are `ſ` (U+017F, folds to s) and
     the Kelvin sign (U+212A, folds to k); each is added only when the
     query has its letter;
   - a query with any other character outside ASCII is not given to
     `grep`: ede [reads the files](#reading-the-files).
4. **The list.** ede takes at most 100,000 names or 8 MiB of output and
   then ends the command; the Summary says `Stopped after 100,000 files
   with a possible match`. As stage 06 built them, commands keep 1 MiB
   of output and hand it over when the command has ended; this stage
   lets this command hand its output over while it runs, up to the 8
   MiB. Names of files that are open as Tabs are
   dropped. A file reached twice through a link is kept once (by the path
   the server reports for it). Hidden names are judged by the names on
   the way from the opened folder, as `find` does and as the local walk
   does ([`search/folder.rs`](../../../src/editor/search/folder.rs)): a
   link with a plain name that leads into a hidden folder is searched in
   both. `.git` is judged by where a file really is, as locally
   (`into_git` there): a candidate whose reported path has a part named
   `.git` that is not part of the opened folder's own real path is
   dropped. `find` judges only the name of a link, and a link with a
   plain name can lead into Git's own files, which Replace All must never
   rewrite. When ede walks the tree itself (no commands), it makes the
   same check with `REALPATH` for every link it follows. The list is put
   in tree order.
5. **Reading.** ede reads each listed file over SFTP, up to 4 at a time,
   and searches it with its own matcher, applying its own rules for
   binary and non-UTF-8 files. Results are added in tree order after the
   Tabs' results.

- Status while the command runs: `Searching on web1…`; then `Searching N
  files…` as locally. **Cancel search** and Escape end the command and
  keep what was found.
- What `find` and `grep` print as errors is counted, not shown line by
  line: the Summary gains `N folders or files could not be read on web1`.
- The Summary's per-file counts cover the files ede read. It adds the
  line `Files without a possible match were not read (picked by the
  server's grep)`.

### Reading the files

Used for a login that allows only file transfer, a server without `find`
or `grep`, and the query case above. ede walks the folder over SFTP in
tree order with the rules and limits of the local walk (100,000 files,
links followed with the loop check of stage 09) and reads every file that
is not left out. Status: `Searching N files on web1 (reading each
file)…`. The Summary gains the line `Every file was read over the
connection`.

### Not Connected

The Tabs are searched. The folder's files are not, and nothing waits: the
Summary says `Files that are not open were not searched: not connected to
web1`. A drop during a search ends the folder part with the same line and
keeps the results found.

### Replace All

As locally: it counts first, then opens every affected file that is not
open as a Tab with the change unsaved (each is read from the server),
one Undo step per file. Nothing is written to the server until the user
saves. With a list that stopped at its limit, the confirmation says so, as
the local one does for its limit.

## Follow Remote File…

A new entry in the **Streams** menu, under **Follow File…**. Follow File
keeps meaning this computer in every Session; used in a server's Session
it opens the follower in a new local Session, with the first line `On this
computer. The file is followed in a new local Session.` This part was
built in [stage 07](07_server_files.md#what-works-as-it-does-locally).
Stage 10 changes nothing about it, and check C14 repeats it.

```text
┌ Follow Remote File ──────────────────────────────────────────────────┐
│                                                                      │
│   access.log                                                         │
│   access.log.1                                                       │
│ > error.log                                                          │
│                                                                      │
│──────────────────────────────────────────────────────────────────────│
│ Server web1  rt@web1.example.com                            [Change] │
│ Path   /var/log/nginx/                                               │
│ [Up]                                               [Follow] [Cancel] │
└──────────────────────────────────────────────────────────────────────┘
```

- It is the Open Remote dialog with both steps, the padding, and
  **[Follow]** in place of Open and Open Folder.
- Step 1's first line reads `Pick an SSH server, or type an ssh://
  address below`. An HTTP(S) address is answered with `Follow needs an
  ssh:// address. For HTTP(S), open the address and use Poll Remote Tab.`
- The follower opens where a file of that server opens (stage 07): as a
  Tab in a Session on that target, or in a new Session on it.
- At launch: `ede --follow ssh://web1/var/log/syslog`, one path, as today.

**How it follows.** A live Tab as a local follower is: read-only, opening
at the tail, with **Follow: On/Off**, Find over what was read, the caps on
live sources (four at a time, 2 GiB each, 8 GiB together, counted with the
local ones), and **Export Retained Copy**.

- ede opens the file, reads it from the start, and then asks once a
  second for its size (`FSTAT` on the open file and `STAT` on the path)
  and reads what was added.
- **Replaced or cut short.** The server gives no file identity, and the
  two answers above are taken at slightly different moments: on a log
  that is being written they often differ in size or time although the
  file is the same (seen in 7 of 300 rounds). A difference alone
  therefore proves nothing. ede decides as follows, and reports the
  boundary in Tab Details as the local follower does:
  - the open file is shorter than what ede has read: it was cut short;
    ede follows from its start;
  - the path's answer differs from the open file's in size, time or
    owner: ede opens the path anew and compares. On a busy file this
    happens now and then and costs three small requests.
  - **Comparing:** ede reads, through the newly opened file, the 4 KiB
    before its position (less for a shorter file) and compares them with
    what it has. When they match it is the same file: ede goes on with
    the new one from its position and closes the old. When they do not
    match, or the new file is shorter than the position, the path names a
    new file: ede reads the old one to its end, then follows the new one
    from its start.
- **Not Connected.** The Tab keeps what it has and shows `waiting for
  web1` where a follower shows its state. After the reconnect ede opens
  the path again and compares the last 4 KiB before its position (less
  for a shorter file) with what it has. When they match it goes on from
  its position; otherwise it treats the file as replaced.
- Export Retained Copy in a server's Session saves on the server, as Save
  As does there; Save Copy to This Computer writes it here.

## README

"Find": a part on servers (how files are picked, the two cases that read
every file, the Summary lines, the line-break limit without `grep
--null`, the two differences from a local search). "Streams": Follow Remote File, how replacement is noticed
without a file identity, what happens during a drop.

## Acceptance and checks

The fixture folder holds: matching and non-matching files, `.git` as a
folder and as a file, hidden files and folders, a file over 16 MiB with a
match, a binary file with a match, a file that is not UTF-8, a file with a
line break in its name, a link to a folder inside, a link back to the top,
an unreadable folder, the letters `ſ` and the Kelvin sign, a link named
`vendor` that leads to a `.git` folder outside the tree with a matching
file, a link named `conf` that leads to a hidden folder with a matching
file, and a matching file behind a chain of four links.

| Check | Criterion |
| --- | --- |
| C1 | **Same results as locally.** For a table of queries (ASCII and not, Match case on and off, Whole Word on and off, with Tab and line break, with a single quote, `$(reboot)` and a backslash), the results in the server's folder Session equal, entry for entry and in order, the results of the same tree in a local folder Session, with one stated exception: the file behind the chain of four links is found on the server with commands and not locally. Run against the server with commands and the one without (which walks as the local search does and gives the local result exactly). |
| C2 | **Only candidates are read.** With commands, a search in a tree of 3,000 files of which 4 match sends read requests for at most the candidate files (counted by the fault hook); without commands every file that is not left out is read. |
| C3 | **Folding.** With Match case off, `ks` finds a file that holds only `ſ` and the Kelvin sign forms; a unit test derives, from ede's matcher, every character outside ASCII that matches an ASCII letter and fails when the list in the code differs. A query with `é` and Match case off is not given to `grep` and still finds `É`. |
| C4 | **Left out.** `.git`, hidden entries (per the option), the large file, the binary file and the non-UTF-8 file give no result in either mode. The file behind the link `vendor` gives no result in either mode, as locally: it lies in a `.git` folder. The file behind the link `conf` is found in both modes, as locally: hidden names are judged on the way from the opened folder. The Summary's skip counts for files ede read are right. |
| C5 | **Links.** A file reached through a link and directly gives one result; the loop ends the walk of that branch in both modes. |
| C6 | **Quoting.** The folder `it's $(touch /tmp/x) here` and the queries of C1 run nothing but the search (the marker file is never created) and find their matches. |
| C7 | **Limits and cancel.** With the limit lowered in the test, the list stops with its Summary line; Cancel ends the server's command within 2 seconds (no `find` or `grep` of the test user is left, checked while a slow stand-in `grep` is in the middle of a batch) and keeps the results. Quitting ede, and `kill -9` of ede, during a search leave none either. |
| C8 | **Without `grep --null`** (a stand-in `grep` in the server's `PATH` that refuses it): results are right except for the file with the line break, which is not found; no error is shown. |
| C9 | **Not Connected and dropped.** A search while cut searches the Tabs and adds the line; a cut during the search keeps the results and adds the line; nothing waits. |
| C10 | **Replace All.** In a server's folder Session it counts Tabs and files, opens the affected files as unsaved Tabs with one Undo step each, and writes nothing to the server (the files' bytes and times are unchanged) until Save. |
| C11 | **Follow.** Lines appended on the server appear within 2 seconds; the Tab opens at the tail; Follow Off keeps the view. A file of 64 MiB is followed from its start. |
| C12 | **Replaced and cut short.** Rename-and-recreate (rotation), truncate-then-write, and remove-then-recreate each continue with the new content and report the boundary; nothing of the old file's end is lost in the rotation case. **A busy file is not a new file:** with a writer that appends 200 lines a second for 60 seconds, and a stand-in server that answers the two size questions with different values in every round, the Tab holds every line exactly once and reports no boundary. |
| C13 | **Follow through a drop.** Cut for 10 seconds while lines are appended: after the reconnect the Tab holds every line once. The same with a rotation during the cut: the new file is followed from its start. |
| C14 | **Where it opens.** Follow Remote File from a local Session and from a Session on the same and on another server; Follow File in a server's Session opens in a new local Session with its line; the HTTP(S) answer; `--follow ssh://…` at launch. |
| C15 | **Caps.** Server followers count toward the four live sources and the byte caps with local ones. |
| C16 | **Dialog and texts.** Interface tests of the Follow Remote File dialog (both steps, padding, first lines), the Streams menu order, the status and Summary lines. |
| C17 | A terminal test: search a server folder from the Find form and open a result; follow a server log and see an appended line. |
| Regression | The commands of stage 05; every local search and follower test of 0.4.0. |

Mutation checks:

- With the extra `-e` arguments for `ſ` and the Kelvin sign removed, C3
  fails.
- With `-i` used for a non-ASCII query, C3 fails.
- With the single-quote rule removed, C6 fails.
- With candidates not checked again by ede's matcher, C1 fails for Whole
  Word.
- With the 4 KiB comparison after a reconnect removed, C13's rotation
  case fails.
- With any difference between the two answers taken as "replaced", C12's
  busy-file case fails (lines appear twice).
- With candidates not checked against their reported path, C4's `vendor`
  case fails.

## Validation record

Status: pending. Design draft; no check has been run.
