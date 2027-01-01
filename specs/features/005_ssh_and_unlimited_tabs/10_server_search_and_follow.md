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

Three differences from a local folder search remain, and the README names
them:

- **Links.** The server's `find` follows a chain of links of any length;
  the local walk stops after three. A file that can only be reached
  through a longer chain is found on a server and not locally.
- **Hard links.** SFTP does not tell that two names are one file. It is
  searched under both.
- **Which files were read.** The Summary's counts of files left out cover
  the files ede read, not the files the server's `grep` passed over.

### How the files are picked

1. **Capabilities.** Once per Connection ede runs one command that tells
   it whether the login allows commands, and whether `sh`, `find` and
   `grep` do what the command below asks of them. A login without them
   uses [reading the files](#reading-the-files).
2. **The command.** It runs in the form of [stage
   06](06_logging_in.md#commands-on-the-server), which is what lets
   Cancel end it. The folders and the query are written into it inside
   single quotes by the one quoting function (`quoted` in
   `src/ssh/command.rs`, there since stage 06 and used by stage 07).
   `COMMAND` is:

   ```sh
   ( LC_ALL=C; export LC_ALL; unset GREP_OPTIONS
     cd -- 'FOLDER' || exit 3
     n=0; for f in 'NAME' …; do
       [ -e "./$f" ] || [ -L "./$f" ] || n=$((n+1))
     done
     [ $n -le HALF ] || exit 3
     ede_grep='…'
     ede_links='…'
     export ede_grep ede_links
     exec find 'ROOT/.' … \( -name .git -o -name '.*' ! -name . \) -prune -o \
       -type f -size 0 \( -name kmsg -o -name pagemap -o -name revision \
         -o -name 'trace_pipe*' \) \
         -exec sh -c '…' sh {} + -o \
       -type l -exec sh -c 'eval "$ede_links"' sh {} + -o \
       -type f ! -size +32768 -exec sh -c 'eval "$ede_grep"' f {} + )
   ```

   `ede_grep` looks into files and `ede_links` at links:

   ```sh
   unset ede_grep
   printf '//%s\0' "$0"
   grep -l -F -e 'QUERY' -- "$@"
   [ $? -gt 2 ] || printf '//e\0'
   ```

   ```sh
   unset ede_links
   printf '//w\0'
   k=
   ( for l do
       [ -d "$l" ] || continue
       if cd -P -- "$l"; then
         c=$PWD
         while c=${c%/*}; [ -n "$c" ] && [ -r "$c" ]; do :; done
         printf '//d\0%s\0%s\0%s\0' "$l" "$PWD" "$c"
       else
         printf '//d\0%s\0\0\0' "$l"
       fi
     done
     exit 0 ) 2>/dev/null || k=1
   find -L "$@" -prune -type f ! -size +32768 \
     -exec sh -c 'eval "$ede_grep"' l {} +
   [ $? -gt 1 ] || [ "$k" ] || printf '//e\0'
   ```

   - **The same folder.** `NAME` are the first 50 names that the file
     transfer lists in the opened folder. When it can not be entered, or
     more than half of them are not there, its path is another folder for
     the programs. The command ends with 3, and ede [reads the
     files](#reading-the-files). Only the first round looks at the names.
   - **Files without an end.** `/proc/kmsg`, `/proc/N/pagemap`,
     `trace_pipe` and AppArmor's `revision` give text for ever or wait for
     more. They say that they have 0 bytes, and an ordinary file of 0 bytes
     has no match, so files of these names are not read when they are that
     short. They are counted as unreadable, except an ordinary file with
     the name `revision`, outside of `/sys`.
   - **Too many names.** The `find` of BusyBox gives a program so many
     names at once that nothing starts when the environment is large
     (`sh: Argument list too long`). ede then reads the files.
   - With **Show hidden files** on, the `-name '.*'` part is left out.
   - `-size +32768` leaves out files over 16 MiB.
   - **`find` follows no links.** One that does (`-L`) comes to a folder
     once for each way that leads there. In a workspace whose packages
     link to each other these ways are too many to count. `ede_links`
     names each link that leads to a folder, the full path of that folder,
     and the lowest folder above it that can not be listed.
   - **Rounds.** The first round walks the opened folder. A folder that a
     link leads to and that no walk comes to is walked in the next round,
     by its full path, and so on until there is none. A walk does not come
     to a folder outside of it, to one that it leaves out, or to one below
     a folder that can not be listed.
   - **Whole or not.** `//f`, `//l` and `//w` say that a program starts,
     and `//e` that it did its work. One that was killed leaves its `//e`
     out. A line of the error output of `find` or `grep` that names no
     path (`grep: memory exhausted`) says the same.
   - **Names with a line break.** `grep` ends each name with a line break.
     No path has two slashes in a row, and only the root of a walk is
     followed by `/./`. So the next name, or the next `//`, is told from
     the rest of a name.
   - The programs come in the environment, because `find` puts names in
     the place of every `{}` in an argument, and a query can hold `{}`.
   - `grep` looks at one line at a time. Of a query with line breaks it
     gets the longest line, and of a long line the first 1,000 bytes: GNU
     `grep` takes seconds to get ready for a longer one.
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
4. **The list.** ede takes at most 100,000 files whose names have 8 MiB
   together, 100,000 links to folders and 64 MiB of output, and then ends
   the command; the Summary says `Stopped after 100,000 files with a
   possible match`. As stage 06 built them, commands keep 1 MiB of output
   and hand it over when the command has ended; this stage lets this
   command hand its output over while it runs.

   From the files and the links ede works out how a walk that follows
   links comes to each file: in tree order, through each folder once, by
   the first way that leads there. So a file has the same path in the
   results as locally, and the results have the same order. A way of 4,096
   bytes or more is not gone; what is only there is counted as unreadable.
   Names of files that are open as Tabs are dropped. A file reached twice
   through a link is kept once (by the path the server reports for it). Hidden names are judged by the names on
   the way from the opened folder, as `find` does and as the local walk
   does ([`search/folder.rs`](../../../src/editor/search/folder.rs)): a
   link with a plain name that leads into a hidden folder is searched in
   both. `.git` is judged by where a file really is, as locally
   (`into_git` there): a candidate whose reported path has a part named
   `.git` that is not part of the opened folder's own real path is
   dropped. `find` judges only the name of a link, and a link with a
   plain name can lead into Git's own files, which Replace All must never
   rewrite. When ede walks the tree itself (no commands), it makes the
   same check with `REALPATH` for every link it follows.
5. **Reading.** ede reads each listed file over SFTP, up to 4 at a time,
   and searches it with its own matcher, applying its own rules for
   binary and non-UTF-8 files. Results are added in tree order after the
   Tabs' results.

- Status while the command runs: `Searching on web1…`; then `Searching N
  files…` as locally. **Cancel search** and Escape end the command and
  keep what was found.
- When a program ends by a signal or fails (the server kills it, for
  example), the names that came are searched and the Summary says `The
  search on web1 ended early: some files may be missing`. When the reason
  is that the connection ended, the search ends as [not
  connected](#not-connected).
- What `find` and `grep` print as errors is counted, not shown line by
  line: the Summary gains `N folders or files could not be read on web1`.
- The Summary's per-file counts cover the files ede read. It adds the
  line `Files without a possible match were not read (picked by the
  server's grep)`.

### Reading the files

Used for a login that allows only file transfer, a server without `find`
or `grep` of use, a folder that these programs do not come to, and the
query case above. ede walks the folder over SFTP in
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
  - **ede reads the open file to its end first**, and looks only then
    what is at the path. What it finds there waits meanwhile, so that a
    file is followed also when it is replaced again right away;
  - the open file is shorter than what ede has read: it was cut short;
    ede follows from its start. A file that was found at the path waits
    until that is read, as it does for the last lines of an old file.
    When the open file is empty then, ede does not compare the two before
    a look that finds no change, because a program that writes its file
    anew empties it first;
  - the open file changed since the last look (in size, time or owner):
    ede reads the 4 KiB before its position again together with the new
    text. When they are not what it has, the file was cut short and
    written again, and ede follows from its start. The server's times are
    in whole seconds, so ede does this once more at the first look that
    finds no change;
  - the path's answer differs from the open file's in size, time or
    owner: ede opens the path anew and compares. On a busy file this
    happens now and then and costs three small requests.
  - **Comparing:** ede reads, through the newly opened file, the 4 KiB
    before its position (less for a shorter file) and compares them with
    what it has. When they match it is the same file: ede goes on with
    the new one from its position and closes the old. When they do not
    match, or the new file is shorter than the position, the path names a
    new file: ede reads the old one to its end, then follows the new one
    from its start. Whoever writes the file goes over to the new one a
    little later, so ede stays with the old one until a look finds that it
    has not grown, and for five looks at most.
- **Not Connected.** The Tab keeps what it has and shows `waiting for
  web1` where a follower shows its state. After the reconnect ede opens
  the path again and compares the last 4 KiB before its position (less
  for a shorter file) with what it has. When they match it goes on from
  its position; otherwise it treats the file as replaced, and Tab Details
  says `File replaced while not connected`. A follower that is opened
  while not connected waits in the same way.
- Export Retained Copy in a server's Session saves on the server, as Save
  As does there; Save Copy to This Computer writes it here.

## README

"Find": a part on servers (how files are picked, the two cases that read
every file, the Summary lines, the three differences from a local search). "Streams": Follow Remote File, how replacement is noticed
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
| C1 | **Same results as locally.** For a table of queries (ASCII and not, Match case on and off, Whole Word on and off, with Tab and line break, with a single quote, `$(reboot)` and a backslash), the results in the server's folder Session equal, entry for entry and in order, the results of the same tree in a local folder Session, with one stated exception: the file behind the chain of four links is found on the server and not locally. Run against the server with commands and the one without. |
| C2 | **Only candidates are read.** With commands, a search in a tree of 3,000 files of which 4 match sends read requests for at most the candidate files (counted by the fault hook); without commands every file that is not left out is read. |
| C3 | **Folding.** With Match case off, `ks` finds a file that holds only `ſ` and the Kelvin sign forms; a unit test derives, from ede's matcher, every character outside ASCII that matches an ASCII letter and fails when the list in the code differs. A query with `é` and Match case off is not given to `grep` and still finds `É`. |
| C4 | **Left out.** `.git`, hidden entries (per the option), the large file, the binary file and the non-UTF-8 file give no result in either mode. The file behind the link `vendor` gives no result in either mode, as locally: it lies in a `.git` folder. The file behind the link `conf` is found in both modes, as locally: hidden names are judged on the way from the opened folder. The Summary's skip counts for files ede read are right. |
| C5 | **Links.** A file reached through a link and directly gives one result; the loop ends the walk of that branch in both modes. Folders that all have links to each other are walked once, and give the local results. |
| C6 | **Quoting.** The folder `it's $(touch /tmp/x) here` and the queries of C1 run nothing but the search (the marker file is never created) and find their matches. |
| C7 | **Limits and cancel.** With the limit lowered in the test, the list stops with its Summary line; Cancel ends the server's command within 2 seconds (no `find` or `grep` of the test user is left, checked while a slow stand-in `grep` is in the middle of a batch) and keeps the results. Quitting ede, and `kill -9` of ede, during a search leave none either. |
| C8 | **BusyBox.** A server with the `sh`, `find` and `grep` of BusyBox gives the results of C1, the file with the line break included. |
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

## Implementation notes and amendments

Each item says what the first text of this stage said, what is built, and
why. All of them are choices or findings of the implementation. **The
user has not seen them.** The body above is corrected where it said
something else. No approved rule and no decision of the user is changed.

### Search

- **Links.** C1 said that on a server without commands the walk stops
  after three links, as locally. There the server follows the links as
  well (`STAT`, `REALPATH`), and ede can not count them without asking for
  each. So a chain of any length is followed on a server in both ways of
  searching.
- **Links between folders.** The first text used `find -L`. It walks a
  folder again for every way that leads there: with 20 packages that link
  to each other it did not end, and the limit cut off files that no local
  search misses. `find` now follows no links, and ede works out the rest
  ([`server/places.rs`](../../../src/editor/search/server/places.rs)).
  BusyBox, whose `find -L` walks a loop for ever, is of use for the same
  reason.
- **`grep --null`** is not used any more. BusyBox does not have it, and a
  file with a line break in its name was not found without it.
- **`{}` in a query.** `find` puts names in its place, or refuses it, so
  that such a query found nothing.
- **A query with line breaks** can not be given to `grep` as it is, which
  would take it for several queries. It gets the longest line, and ede's
  matcher decides.
- **Hard links.** A local search finds a file with two names once, by its
  device and inode. SFTP tells neither, so it is found under both names.
- **A server that ends the programs** leaves a list that is not whole. The
  first text did not say what then. What came is searched, the Summary
  says `The search on web1 ended early: some files may be missing`, and
  Replace All asks for a new search. `find` does not say when a `grep`
  that it started was killed, so each one says itself that it did its
  work.
- **Files of an untrue size,** such as those in `/proc` (0 bytes) and
  `/sys` (4,096), are read to their end, as locally.
- **The end of a command** has to reach the programs that the programs of
  the command have started. The script of stage 06 now goes down level by
  level and stops each program. They go on from the bottom up: the command
  itself ends the script, and what is still stopped then would stay.
- **Paths that the programs do not know.** The file transfer of a server can
  show other paths than its programs see. When the opened folder is not
  there for `sh`, or has other names in it, ede reads the files itself.
- **`/proc/kmsg`** is not read over file transfer either. `sftp-server`
  answers nothing else while it waits there. It is counted as unreadable, as
  locally, and so are the other files that wait. A link to such a file is still given to `grep`, which then waits
  until **Cancel search**.
- **Replace All.** Not connected at the start, it works on the Tabs, and
  the confirmation says that the files were not searched. When the
  connection drops during the count, it is refused as after a search that
  was cancelled. When it drops while the question is open, the Summary
  says of each file that could not be opened `b.txt was not changed: Not
  connected to web1`.
- **The number in the limit's notice** is the one that was reached. 8 MiB
  of names can come before 100,000 files.
- **`GREP_OPTIONS`** of the account is not used. It could colour the names.

- **From the [final checks](12_final_checks.md).** What a server names has a
  bound in memory: 128 MiB for the names of a walk, which then ends with
  `Stopped: too many or too long names in the folder`, 64 MiB for what `find`
  picks, and the messages of a program count with its output. A save during a
  search waits for its turn on a server that allows few commands at a time
  (`MaxSessions`), and is no longer refused.

### Following

- **What was cut short and written again between two looks** can be longer
  than before, and the first text would have gone on in the middle of the
  new text. The 4 KiB before the position are now read again with every
  round of new text.
- **The end of the old file.** The first text went over to the new file as
  soon as the old one was read. A program that is told to open its log
  anew writes some more lines to the old one first. See the five looks
  above.
- **An open file that fails** for another reason than the connection, such
  as a network folder on the server that went away, is opened again. If
  what is there then has another text, the boundary is called `Rotation
  with a gap in the old file`, as locally.
- **What can not be followed.** A folder, a pipe or a device is refused
  with `Not a regular file`. ede asks before it opens, as opening a pipe
  would never end.
- **The state in the status row** is covered by the news of the connection
  until the next key, as every other state.
- **The dialog.** `ssh://web1` and `ssh://web1/logs` are addresses of
  folders. They lead to step 2 in that folder, so that a file can be
  picked there.
- **At launch,** `--follow` with an address that leads to a folder is
  refused in the window, as only the server knows it: `Open old on web1: a
  folder cannot be opened with piped input or --follow`.
- **Export Retained Copy** in a server's Session starts in the folder of
  the followed file. As locally, it is offered once the capture has
  stopped, and refuses the path of the followed file and what it led to,
  even while nothing is there, and what a link at that path leads to now.
  Save Copy to This Computer takes the same
  path here.
- **What can not be noticed.** A file that is at the path for less than the
  second between two looks is not seen. Of a file that was empty when the
  connection dropped, nothing tells whether it was replaced. What was cut
  short and written again just before the connection dropped, and then
  replaced, is lost; Tab Details say `File truncated or rewritten`.

### After the reviews

Two separate reviews found these faults. Each one is fixed, with tests, and
the body above says how it is now.

- **Folders with links to each other** were walked once for every way that
  leads there, and files were missing in the results.
- **A `grep` that was killed or ran out of memory** left a list that
  counted as whole.
- **A connection that ended before the first name came** was told as an
  early end, and not as `not connected`.
- **A log that was replaced twice in a row** lost the file in between, and
  one that was empty and then replaced lost what it got last.
- **A new file of the same length and second** went unnoticed.
- **Export Retained Copy** could take the name of the log while the log was
  missing for a moment, and **Save Copy to This Computer** refused the same
  path here.
- Smaller ones: files of an untrue size, output without an end, a wrong
  text after Replace All without a connection, a link to a device counted as
  unreadable.

Two more came to light while these were fixed: a query with `{}` found
nothing, and a cancelled command could leave stopped programs on the server.

A third review looked at these fixes only. It compared about 4,500 random
trees with a local search, gave a follower about 1,400 random orders of
writes, rotations and drops, and cancelled about 1,700 commands. It found, and
now are fixed with tests:

- With the `find` of BusyBox and a large environment, most files of a large
  folder were missing (and that was said).
- A match in a folder whose name ends with a line break was missing when
  nothing came after it.
- The opened path can be another folder for the programs.
- `/proc/kmsg` stopped a search of `/`, and the file transfer with it.
- Text was lost when a log was written anew and then replaced between two
  looks. Now it comes, and then the new file.
- Export could take the name that a link leads to now. The limit was told for
  a list that was whole. A killed loop over the links went unnoticed.

A fourth one looked at what had changed since. The fix for the log that is
written anew gave up the file that waits: that one was lost when it was
replaced as well, and never came when the old one was written anew for ever.
Now it waits on, for the five looks at most. A last look at this found that
the text was still lost when a look came between the emptying and the
writing, which is fixed as well.

### Three tests that failed on the user's Mac

- **`working_files_stay_in_the_profile`** read a file that was still being
  saved. The Tab's `*` becomes `*↑` when the save starts, and the test took
  that for its end. Shown with a disk that was made slow; the save was right.
- **`ssh_connection_comes_back`** cut the connection between the text on
  screen and `Opened notes.txt…`, which then covered the news.
- **`saving_a_remote_tab_switches_it_to_the_local_copy`** expected an empty
  list of servers. ede finds `~/.ssh/config` through the account, as `ssh`
  does, and not through `HOME`. Only the tests that start the whole
  program reach the real one, and they only read it. All of them passed
  with a config that has hosts and options.

Two tests failed on GitHub's Mac now and then because a click ended when
something else came on screen between its press and its release:
`open_folder_in_open_remote` (from stage 09; the servers of the ssh config
come after the targets) and `followers_share_four_places`. They wait for
that now.

## Validation record

Status: implemented on `stage/server_search_and_follow` at
`0.5.0-dev.10`, based on `9eb57f1` of `feat/ssh-and-unlimited-tabs`.

The checks ran on Linux with OpenSSH_9.6p1, GNU `find` and `grep`, and the
`find` and `grep` of BusyBox. The results and the planted faults are the
implementer's.

### Tests for each check

"pick" is `mod tests` of [`src/ssh/find.rs`](../../../src/ssh/find.rs),
"scan" that of
[`src/editor/search/server.rs`](../../../src/editor/search/server.rs),
"follower" that of [`src/stream/server.rs`](../../../src/stream/server.rs),
"find window" is
[`src/runtime/server_files/search.rs`](../../../src/runtime/server_files/search.rs)
and "follow window"
[`src/runtime/server_files/following.rs`](../../../src/runtime/server_files/following.rs),
which run the whole program with a screen, and "terminal" is
[`tests/terminal/ssh.rs`](../../../tests/terminal/ssh.rs).

| Check | Tests |
| --- | --- |
| C1 | scan: `a_server_gives_the_results_of_this_computer`, `any_tree_gives_the_results_of_this_computer` (30 trees with links between their folders), `a_long_chain_of_links_is_followed_on_a_server`, `files_of_an_untrue_size_are_read_to_their_end`, `a_folder_that_the_programs_do_not_find_is_read`, `a_file_that_gives_no_answer_is_not_read`. pick: `a_folder_that_is_another_one_for_the_programs_is_noticed`, `files_without_an_end_are_not_read`, `output_is_taken_apart_wherever_it_is_cut`. |
| C2 | scan: `only_candidates_are_read`. |
| C3 | pick: `every_other_form_of_a_letter_is_known`, `what_grep_looks_for_misses_nothing`, `files_are_picked_by_the_server`. scan: `a_server_gives_the_results_of_this_computer`. |
| C4, C5 | scan: `a_server_gives_the_results_of_this_computer`, `folders_that_lead_to_each_other_are_searched_once`, `what_can_not_be_read_is_counted` (not as root), `open_files_are_left_to_the_tabs`. pick: `a_folder_below_one_that_can_not_be_listed_is_told` (not as root). |
| C6 | pick: `files_are_picked_by_the_server`. scan: `a_server_gives_the_results_of_this_computer`. |
| C7 | scan: `a_limit_ends_the_search`, `as_many_files_as_may_be_are_all_of_them`, `cancel_ends_the_search`. terminal: `ssh_search_on_a_server_ends_with_ede`. |
| C8 | pick: `busybox_picks_the_same_files`. All tests of "scan" that compare servers have one with the programs of BusyBox. scan: `a_server_that_can_not_start_grep_is_read`. |
| C9 | scan: `a_cut_ends_the_search_and_keeps_the_results`, `a_server_that_goes_while_it_picks_is_not_a_part`, `an_early_end_is_said`. pick: `a_program_that_is_killed_or_fails_gives_a_part`, `a_program_that_did_not_end_its_work_is_noticed`. find window: `find_without_a_connection`, `a_search_that_the_server_ended_early`. |
| C10 | find window: `replace_all_in_the_folder_of_a_server`, `replace_all_after_the_connection_ended`. |
| C11 | follower: `a_growing_file_is_followed` (64 MiB). follow window: `a_file_of_a_server_is_followed`. |
| C12 | follower: `a_new_file_is_followed_from_its_start`, `a_new_file_is_followed_after_a_while`, `what_a_file_got_before_it_was_replaced_is_read`, `a_file_between_two_others_is_read`, `a_file_written_anew_and_then_replaced_is_read_before_the_next`, `a_file_that_waits_stays_when_the_open_one_is_written_anew`, `a_file_that_is_written_anew_for_ever_is_left`, `a_file_that_is_empty_for_a_moment_is_read_before_the_next`, `a_new_file_with_the_same_length_and_time_is_noticed`, `a_file_that_grows_while_it_is_compared_is_the_same`, `a_busy_file_is_one_file`. The last one looks 300 times, once a millisecond and not once a second, and the file grows between the two questions of every look. |
| C13 | follower: `a_dropped_connection_loses_no_line` (also cut at each of its requests), `a_drop_is_told_from_an_older_error`. follow window: `a_follower_waits_for_its_server`. |
| C14 | follow window: `a_file_of_a_server_is_followed`, `a_followed_file_stays_with_its_server`, `a_launch_follows_a_file_of_a_server`, `letters_after_the_name_of_a_file_to_follow_change_no_text`. |
| C15 | follow window: `followers_share_four_places`. |
| C16 | find window: `find_searches_the_folder_of_a_server`. follow window: `a_file_of_a_server_is_followed`, `the_text_of_a_follower_is_exported_to_its_server`, `a_copy_of_a_follower_takes_the_name_of_its_file_only_elsewhere`. |
| C17 | terminal: `ssh_server_folder_is_searched_and_a_log_followed`. |

### Planted faults

Run on 2026-12-29 with the code as it is after the reviews. Each fault was
noticed by the tests named. Those that the stage asks for:

| Fault | Tests that failed |
| --- | --- |
| No `-e` for `ſ` and the Kelvin sign | `a_server_gives_the_results_of_this_computer`, `files_are_picked_by_the_server`, `busybox_picks_the_same_files`, `what_grep_looks_for_misses_nothing` |
| `-i` for a query outside ASCII | the same |
| No rule for a single quote | `files_are_picked_by_the_server`, `a_word_is_quoted_for_the_shell` and many more |
| Files that `grep` named are not checked for Whole Word | `a_server_gives_the_results_of_this_computer` |
| No comparison after a reconnect | `a_dropped_connection_loses_no_line`, `a_follower_waits_for_its_server` |
| Any difference counts as "replaced" | `a_busy_file_is_one_file` |
| The reported path is not looked at for `.git` | `a_server_gives_the_results_of_this_computer` |

Added to these, for the search:

| Fault | Tests that failed |
| --- | --- |
| Hidden files are not left out by `find` | `a_server_gives_the_results_of_this_computer`, `files_are_picked_by_the_server` |
| A failure that `grep` or `find` tells is passed over | `a_program_that_is_killed_or_fails_gives_a_part` |
| A missing `//e` is passed over | `a_program_that_did_not_end_its_work_is_noticed`, `an_early_end_is_said` |
| The loop over the links has no end mark | `a_program_that_is_killed_or_fails_gives_a_part` |
| A name that was cut off is taken | `a_program_that_did_not_end_its_work_is_noticed` |
| A line break always ends a name | `files_are_picked_by_the_server`, `output_is_taken_apart_wherever_it_is_cut` |
| The next mark does not end a name | the same |
| Links are walked through by the inner `find` | `folders_that_lead_to_each_other_are_searched_once`, `files_are_picked_by_the_server` |
| `grep` gets the whole of a long text | `a_long_text_in_many_files_is_found` |
| A folder that the programs do not come to counts as empty | `a_folder_that_the_programs_do_not_find_is_read` |
| Other names in the folder are passed over; one that is gone is enough | `a_folder_that_is_another_one_for_the_programs_is_noticed` |
| `Argument list too long` counts as an early end | `a_server_that_can_not_start_grep_is_read` |
| Files without an end are given to `grep`; they are read over file transfer (as root) | `files_without_an_end_are_not_read`; `a_file_that_gives_no_answer_is_not_read` |
| What could not be read is not counted, or twice | `a_program_that_is_killed_or_fails_gives_a_part`, `what_can_not_be_read_is_counted` (not as root) |
| A folder below one that can not be listed counts as walked (not as root) | `what_can_not_be_read_is_counted` |
| A folder is walked again although a walk came to it; a file is taken by the first way that was found | `any_tree_gives_the_results_of_this_computer` |
| A way of any length is gone | `folders_that_lead_to_each_other_are_searched_once` |
| A file is searched at each of its paths | `a_server_gives_the_results_of_this_computer` |
| Files that are open are searched again | `open_files_are_left_to_the_tabs`, `replace_all_in_the_folder_of_a_server` |
| The command goes on after the limit | `a_limit_ends_the_search` |
| The limit is told for a list that is whole | `as_many_files_as_may_be_are_all_of_them` |
| A list that is not whole is not told | `an_early_end_is_said`, `a_search_that_the_server_ended_early` |
| A lost connection counts as an early end | `a_server_that_goes_while_it_picks_is_not_a_part` |
| A cut search counts as complete | `find_without_a_connection`, `a_cut_ends_the_search_and_keeps_the_results` |
| A size of 0 is believed | `files_of_an_untrue_size_are_read_to_their_end` |
| Only the first level of programs is ended; nothing is; only the command goes on | `a_cancelled_command_ends_all_that_it_started`, `cancel_ends_the_search` |
| The Summary after Replace All without a connection has no reason | `replace_all_after_the_connection_ended` |

For following:

| Fault | Tests that failed |
| --- | --- |
| No comparison when the open file changed, or no second one when it stands still | `a_new_file_is_followed_from_its_start` |
| The new file is followed at once | `a_new_file_is_followed_from_its_start`, `a_new_file_is_followed_after_a_while` |
| The old file is followed as long as it grows; ede looks at it again when it is about to leave it | `a_new_file_is_followed_after_a_while` |
| The file that waits is given up for a newer one | `a_file_between_two_others_is_read` |
| Nothing is compared when the times are the same | `a_new_file_with_the_same_length_and_time_is_noticed` |
| A file that grew while it was compared counts as shorter | `a_file_that_grows_while_it_is_compared_is_the_same` |
| A file written anew is given up for the one at its path | `a_file_written_anew_and_then_replaced_is_read_before_the_next` |
| The one at its path is given up for a file written anew | `a_file_that_waits_stays_when_the_open_one_is_written_anew` |
| It waits as long as the other one is written anew | `a_file_that_is_written_anew_for_ever_is_left` |
| It is taken at once when the open one is empty | `a_file_that_is_empty_for_a_moment_is_read_before_the_next` |
| A replacement during a drop is not named as such, or an older error is named | `a_drop_is_told_from_an_older_error`, `a_dropped_connection_loses_no_line` |
| Export Retained Copy goes to this computer, takes the name of the log, or the name that a link leads to; Save Copy may not take the same path here | `a_copy_of_a_follower_takes_the_name_of_its_file_only_elsewhere` |
| Letters go on into the Tab before while the new one comes | `letters_after_the_name_of_a_file_to_follow_change_no_text` |
| A follower opens in any server's Session (run on 2026-12-28) | `a_followed_file_stays_with_its_server` |

Two were not noticed: the limit of 100,000 links to folders, and a link that
counts twice for it. Both only bound the work.
