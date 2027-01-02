# ede

A Rust terminal text editor for macOS and Linux.

## Install from crates.io

Building ede requires Rust 1.100.0 or later and a C toolchain for the bundled
syntax grammars. Install the Xcode Command Line Tools on macOS or `build-essential`
on Ubuntu. To install the published crate, run the following commands. `--locked` takes
the versions of its dependencies that ede was tested with.

```sh
cargo install --locked ede
ede --version
```

## Build and run

Install Rust through rustup. `rust-toolchain.toml` pins the toolchain and its
formatting and linting components. Use the same C toolchain as for a crates.io
install.

```sh
cargo build --locked
cargo run --locked
cargo run --locked -- path/to/file.txt
cargo run --locked -- first.txt second.txt
cargo run --locked -- -- -filename.txt
producer | cargo run --locked
cargo run --locked < path/to/input.txt
cargo run --locked -- --follow path/to/current.log
cargo run --locked -- https://example.com/notes.md
cargo run --locked -- ssh://web1/etc/hosts
cargo run --locked -- --follow ssh://web1/var/log/syslog
cargo run --locked -- --safe-config path/to/file.txt
cargo run --locked -- path/to/project
```

Run in a terminal with a usable `TERM`, at least 40 columns by 8 rows. Smaller
windows preserve work and show a resize prompt; return to a supported size to
answer unsaved-change prompts. A terminal that reports no cells, as some do
before their first resize, is treated as too small, and ede draws once it
reports a size. `--help` and `--version` work without a terminal.

A plain launch opens the `default` session. File arguments, stdin, and
`--follow` each start a new session. The header button left of **Tabs** shows
the current session's name; click it to switch, create, rename, or close
sessions. Long names are shortened there and shown in full in the Sessions
list. **Back**, Escape, or a click outside closes the Sessions pane. An empty session shows **Open File** (Ctrl+O) and **New Scratch**
(Ctrl+N).

### Folder sessions

`ede path/to/project` or **Open Folder** in the Open dialog opens a folder in a
new folder session named after it. Opening the same folder again creates
another session, `project (2)`, so separate windows can work on one folder
without affecting each other. A folder argument must be the only path, without
stdin or `--follow`. Rename a folder session like any other; clearing its name
restores the folder's name. The Sessions list shows each folder session's
folder after its name. If the folder is missing or unreadable, the row shows
why in red and the session can be renamed or closed but not opened until the
folder is back. One with kept edits, as after a crash, can be opened all the
same, so that you can save them elsewhere. A profile with a folder session
cannot be opened by ede 0.2.x.

A folder session shows the folder's tree in a panel on the left. Folders show an
orange `>` (collapsed) or `v` (expanded) and a blue name; files show a magenta
`-`. Folders list their contents when first expanded; a large folder shows its
first 5,000 entries. Click a row to select it, click a folder's `>`/`v` or
double-click it to expand or collapse it, and double-click a file to open it
(or switch to its tab). The wheel scrolls the tree. Drag the divider to resize
the panel, or press Alt+Left / Alt+Right in the panel. The orange **‹** tab
on the middle of the divider (Ctrl+B) collapses the panel to a narrow strip
with an orange **›** tab; click the strip to reopen it. Ctrl+T moves focus to the panel and
back; there, the arrow keys, Home, End, PageUp and PageDown move the selection,
Right and Left expand, collapse or move to a child or parent, Enter opens, and
Escape returns to the document. **⚙** opens Folder Options: **Show hidden
files** and **Show action buttons**. Each window keeps its own panel; its
width, collapsed state, options and expanded folders are saved with the session
and restored after Quit. Closing the session discards them.

Right-click a row, or press Shift+F10 in the panel, for **New File**, **New
Folder**, **Rename** and **Delete**; right-click empty space below the tree to
create in the folder itself. iTerm2 keeps right-clicks for its own menu
unless Settings › Pointer › **Right click reported to apps, does not open
menu** is on (and **^-Click reported to apps** for Control-click); Shift+F10
works there either way. GNOME Terminal, Ptyxis and Xfce Terminal keep Shift+F10
for themselves, and tmux in macOS's Terminal.app takes it for another key; use
the right-click there, or bind another key to `folder_context_menu` in the
`folder` context. The **+File**, **+Dir**, **Ren** and **Del**
buttons, Ctrl+R for Rename and the Delete key act on the selected row the same
way. On a folder, New
creates inside it; on a file, next to it. Type the name in the tree and press
Enter; Escape cancels, as does moving focus away, and a click elsewhere in the
panel keeps a valid name. Names may not be empty, `.` or `..`, or contain `/`
or control characters. The file system decides how long a name and its path
may be; a name it finds too long, or an existing name, is refused under the
field, and a rename never replaces another entry. Spaces around a typed name are
trimmed; a Rename that leaves the name as it was shown renames nothing. A new
file opens in a tab.
Renaming a file or folder moves every tab open on it, in every window and
session, unsaved edits included; a file that is still saving must finish first.

Delete removes a file, or a folder with everything in it, permanently; there is
no trash. The confirmation focuses **Cancel** and, for a folder, counts all the
files and subfolders inside it first (**Delete** is offered once counting has finished). If
open tabs in any window or session have unsaved edits inside it, a second
confirmation lists them and asks for **Delete Anyway**; a file that is still
saving must finish first. Escape, **Cancel** or a click outside backs out.
Symlinks are removed, never followed: deleting a link to a folder removes only
the link. If the entry changed after you confirmed, nothing is deleted. A
deletion stops at the first error and reports how much was removed; a long one
shows its progress in the status line. Tabs for deleted files stay open with
the missing-file error, and unsaved edits are kept: Save reports a conflict
rather than recreating the file, and Save As still works. The folder itself
cannot be renamed or deleted from its panel, also where a link to a folder
above it lists the folder again.

Symlinks show an italic name followed by a dim `→`, colored by what they point
to. A link chain is followed at most three links deep; a broken link, a longer
chain or an unreadable target shows a red `-` and the reason in the status line
when selected. A linked folder expands one level at a time like any other, and
may lead outside the opened folder; one that leads back to the opened folder or
a folder above it is marked `loop`, does not expand, and refuses New File and
New Folder. Opening a file through
a link keeps the link's path, and Tab Details also shows the resolved path. New
File, New Folder, Rename and Delete work inside a linked folder outside the
opened folder too; they warn with the real path, and Delete's confirmation
names it.

The tree follows changes made outside ede: folders on screen (or shown within
the last minute) are checked every two seconds and listed again when they
change. **Refresh** in the context menu or Folder Options (or
`refresh_folder_panel`) lists every expanded folder at once, and expanding a
folder again lists it again. The selection stays on its entry, or moves to the
nearest one that remains. If the opened folder disappears, the panel shows
`Folder not found` with **Retry**; tabs and editing carry on, and the tree comes
back with its expanded folders once the folder returns.

#### A folder on a server

**Menu → File → Open Remote…** also opens a folder of a server: pick the server,
then select a folder or type its path and press **[Open Folder]**. Or type its
address, such as `ssh://web1/home/rt/site`, there or when you start ede:
`ede ssh://web1/home/rt/site`. `ssh://web1` alone is your home folder on `web1`,
and `ssh://web1/` is the top of the server.

A folder of a server always opens in a new session, which is named `site @ web1`.
Its panel works like the one of a folder on this computer. Nothing is installed on
the server and no command runs there for the panel, so a login that allows only
file transfer is enough. What is different:

| | On a server |
| --- | --- |
| Heading | It ends with the state of the connection when ede is not connected, such as `(reconnecting)`. Where the panel is narrow, the name in front of it is shortened. |
| Links | The server follows them, however long the chain is. For a broken link the status line shows what the server says. |
| Changes made outside ede | Folders on screen are checked every 5 seconds, at most 64 at a time. |
| Large folders | ede reads at most 50,000 entries of a folder. When there are more, the last row says `or more not shown`. |
| No connection | The tree stays as it was. A folder that was not listed yet shows `Waiting for web1…` while ede tries to connect, and `Not connected to web1` when it does not. Every expanded folder is listed again when ede is connected. When the folder of the session itself was not listed yet, **[Retry]** below that text connects. |

**New File**, **New Folder**, **Rename** and **Delete** need the connection. Without
one they are refused with `Not connected to web1`, and nothing is done later by
itself. You can go on working while the server carries them out. When a new entry
or a rename takes longer than half a second, the status line says
`Waiting for web1…`. **Enter** sends the name to the server. After that **Escape**
only closes the field, and the status line tells you when it is done. A new file
opens in a tab when you have not gone on to something else in the meantime. A
save to the same server waits while a rename there is running.

- A **Rename** never replaces another entry. On a server that takes `readme.md` and
  `README.md` for the same name, you can still change only the capitals, if the
  server can swap files (`posix-rename@openssh.com`). A tab that was opened under the
  other spelling follows, and counts as inside for **Delete**.
- When the connection drops before the server has answered, ede cannot know
  whether **New File**, **New Folder** or **Rename** was done. It looks as soon as it
  is connected again and tells you, for example `Renamed old to new on web1` or
  `old was not renamed`. Your tabs follow only a rename that was done.
- **Delete** counts first, without a limit, and remembers every entry that it
  counted. It removes those and nothing else. When something new has appeared in a
  folder, that stays, its folder with it, and the deletion stops there. When the
  entry changed after ede asked you, nothing is deleted.
- Before ede removes anything in a folder, it checks that this is still the same
  folder and not a link to another one. Someone who can change that folder on the
  server at the very moment of the deletion could still redirect a removal. That is
  so for every program that deletes over SFTP.
- After you press **[Delete]** ede looks at the entry on the server once more. Until
  the deletion starts, **[Cancel]** or Escape gives it up.
- When the connection drops during a deletion, the rest stays on the server, and the
  status line says how much was deleted.
- This ede saves no file into a folder while it deletes that. Another ede, or any
  other program, can. Such a file is deleted too when ede had counted one of that
  name. A tab that has it open keeps its text.

### Starting ede and live tabs

Start with `--safe-config` to use bundled configuration for that run. The
option comes before file arguments, `--`, or `--follow`. Safe mode skips local
highlighting overrides and query files and disables Reload Highlighting. Press
F1 to see the expected config path. Editing and scratch recovery work as usual.

Pipe, FIFO, and regular-file stdin open a read-only **Stdin** tab ahead of any
named files, and ede starts with that tab on screen. Use a foreground
controlling terminal and leave stdout attached to a terminal. A clean text EOF
converts the same tab into an editable, recoverable scratch. `--follow FILE`
requires terminal stdin and accepts exactly one path,
which can be an address such as `ssh://web1/var/log/syslog`.
**Menu → Streams → Follow File…** opens the same kind of read-only follower from the
picker, and **Follow Remote File…** below it one for a file on a server (see
[Following a file on a server](#following-a-file-on-a-server)).

Live tabs open at the tail. The **[Follow: On]** button at the top right of the
editor, on the line under the tabs, switches to **Follow: Off** to keep the
current viewport while ingestion continues; switch it back on to return to the
tail. The same toggle is in Tab Details and in
**Menu → Streams → Follow Live Tab**. Find searches the retained history, and
moving away or selecting text turns Follow off. Followers
track pathname replacement and common truncations. Tab Details reports the
latest detected boundary. Up to four live sources share an 8 GiB payload cap,
with a 2 GiB cap per source. A stopped capture keeps its committed prefix and
offers **Export Retained Copy** to a new path. A failed EOF conversion also
offers **Retry Finish**. Other windows of the session show a live tab without its
text, and cannot close it while the window that reads it is running.

### Files on a server

**Menu → File → Open Remote…** opens a file or a folder on a server over SSH, or
an HTTP(S) address (see [Files over HTTP(S)](#files-over-https)). The first step
lists the targets of **Settings → SSH** and the hosts of your ssh config. Enter
or a double click logs in with your `ssh` (see [SSH](#ssh) for its questions)
and shows the files in your home folder there. **Path** takes a full path, a
name in the folder shown, `~/…`, or an address as in the table below. In a session
on a server the files of that server come first, and **Path** holds their folder: press
Ctrl+A there before you type or paste an address. **[Change]** leads to the list of
servers, and to the field for an address. A folder with more than 50,000 entries is
listed in part; type a name to open any other file in it.

In place of picking a server you can type an address, also when you start ede:

| Address | Opens |
| --- | --- |
| `ssh://web1/etc/hosts` | A file on `web1`, which is a target, a host of your ssh config, or any host name |
| `ssh://rt@files.example.net:2222/srv/x` | The same with a user and a port |
| `ssh://[2001:db8::1]/srv/x` | An IPv6 address |

The path starts at the top of the server and is taken as it is typed: `%20` is
those three characters. `ede ssh://web1/a ssh://web1/b` opens both files in one
new session. Files that are named together must be on one computer, and HTTP(S)
addresses can join them. The address of a folder opens the folder (see
[A folder on a server](#a-folder-on-a-server)).

**Where things open.** A session has the files of one computer: this one, or one
server. The name of a server's session ends with ` @ ` and the server's name.

| What you open | In a local session | In a session on `web1` |
| --- | --- | --- |
| A file on this computer (**Open**) | A tab there | A new local session |
| A file on `web1` (**Open Remote**) | A new session on `web1` | A tab there |
| A folder on this computer (**Open Folder**) | A new local session | A new local session |
| A file on another server (**Open Remote**) | A new session on that server | A new session on that server |
| A file on a server to follow (**Follow Remote File**) | A new session on that server | A tab there for a file on `web1`, else a new session on that server |
| A folder on a server (**Open Remote**) | A new session on that server | A new session on that server |
| An HTTP(S) address (**Open Remote**) | A tab there | A tab there |

**Follow File** also means a file on this computer. From a server's session it
follows the file in a new local session.

A tab of a server's file moves only to a session on the same server, and a tab of
a file on this computer only to a local session. Scratches and HTTP(S) tabs move
anywhere.

**Editing.** The whole file is copied to this computer when it opens. After that
its tab works like any other: editing, Find and Replace, pins, groups and
highlighting need no connection. ede looks every 5 seconds whether the file on
screen changed on the server, and at any other one when you switch to it. A tab
without unsaved changes shows the new text. A change to a text of the same length
within the same second can go unnoticed there. A save finds it, because it compares the
whole text.

**Saving.** **Save** and **Save As** write where the session is. Before a save
replaces a file, ede

1. reads the whole file on the server once more and compares it with what you
   opened. When it differs, the dialog
   `Save conflict` offers to keep editing, to open the version on the server, or
   to save under another name. Only [kept edits](#edits-kept-when-you-quit), which
   have come back after a quit or a crash, can also be put over the changed file.
   Saving a large file therefore takes about as long as opening it and saving it
   together;
2. writes the new text into a new file in the same folder and has the server write
   it to its disk, where the server offers that (OpenSSH does);
3. checks the old file again and swaps the two in one step, so that the file is
   always the old or the new one, also when the connection ends in the middle. File
   transfer has no locks: what somebody else writes in the moment between this check and
   the swap is lost.

The file keeps its permissions. When it is reached through a link, the link
stays. ede does not replace a file that would lose something by it, and says why:

- a file with more than one name (hard links),
- a file whose owner or group ede could not give to the new one,
- a file with a set-user-ID, set-group-ID or sticky bit,
- a file with an access control list, or in a folder that gives one to new files,
- any file for which the server gives no clear answer about these,
- any file on a server that cannot swap two files in one step,
- a file on a Mac that has flags, such as the lock of the Finder.

**Save As** works in all these cases. A file that it makes can be read and written only
by you on the server (mode 0600), as on this computer. The limits: extended attributes and
security labels (SELinux) are not kept by a save on a server. And where the login
allows only file transfer and no commands, ede cannot see access control lists and
those flags, and a save drops them without a word. That can open a file to others: its
group then has the most that the list allowed anybody, and the folder can give the new
file a list of its own. The same goes for a server whose file transfer shows other
folders than its commands, as some storage devices do, for one whose commands never
answer, and for one with the tools of BusyBox and no `getfacl`.

While a file is written, an answer of the server can take 60 seconds, or longer with a
longer drop time, and 10 minutes while its disk finishes the file. ede makes the last step
of one save after the other, so a save to another server can have to wait for that. When
the server stops answering twice during one save, ede does not begin a third time:
`Save failed: web1 stopped answering twice.` Your changes stay in the tab. Only a save
that was cut off as it swapped the two files goes on until the server says which of them
is there. With the new one your file is saved. With the old one ede gives up then as well.

A file named `.ede-save-` and 8 more characters on a server is a save that was not
finished. It can hold the whole text. The ede that made it removes it at its next login.
When that ede ended during the save, the file stays. When no ede is saving in that
folder, you can delete it.

**Save Copy to This Computer…** writes the text of a tab in a server's session,
with its unsaved changes, to a new file on this computer. The tab stays what it
is.

#### Following a file on a server

**Menu → Streams → Follow Remote File…** follows a file that grows on a server, such
as a log. Pick the server and then the file, or type its address. The tab works like
that of a followed file on this computer: it is read-only, opens at its end, counts
as one of the four live sources, and is not restored after a restart. ede asks the
server for new text once a second. A pipe, a device or a folder cannot be followed.

**When the file is replaced.** Over SFTP a server does not tell which file a path
leads to, only its size, its times and its owner, and those of a busy log change all
the time. So ede also remembers the last 4 KiB that it has read. When something
differs, it reads that part again:

- It is still the same: ede goes on where it was.
- It is not, or the file is shorter now: this is a new text, which ede follows from
  its start. When the old file was only renamed, as in log rotation, ede first reads
  it to its end, and stays with it until nothing has been added for a second (for at
  most five).

**Tab Details** says what happened last, for example that the file was replaced. Two
things can go unnoticed: a file that is overwritten with a text that is just as long
and ends the same way, and one that is replaced again within a second.

**When the connection drops**, the tab keeps its text and shows `waiting for web1`.
When ede is connected again it compares the last 4 KiB and goes on after them, so no
line is missing and none comes twice. When the file was replaced in the meantime, ede
follows the new one from its start and says
`File replaced while not connected`: what was added to the old file during that time
is not in the tab. Of a file that was empty when the connection dropped, ede cannot
tell whether it was replaced.

**Save Copy to This Computer…** writes the text to a file on this computer at any time.
**Export Retained Copy** is there once the following has ended by itself, for example at
bytes that are not text. In a session on a server it writes to the server, but never to
the path of the followed file, even while nothing is there.

#### Login and connection

**The connection.** Everything that this ede has open on a server uses one login.
It ends with the last session on that server. When the connection is lost, your
tabs and unsaved changes stay and ede reconnects by itself (see
[When a connection drops](#when-a-connection-drops)). When ede starts it connects
to no server by itself (see
[Sessions on a server after a restart](#sessions-on-a-server-after-a-restart)).
When a target is no longer in Settings, its sessions cannot connect until you add
it again, as the same name could lead to another computer.

ede 0.4.x cannot open a profile that has a session on a server. It reports
`Unknown session record kind` and leaves the data in place. To go back to it, close
those sessions in this version first, and quit every window.

#### What ede does not do on a server

- There is no terminal, no port forwarding and no saving with `sudo`: ede reads and
  writes what the user of the login can.
- Servers that run Windows are not supported.
- A session has the files of one computer.
- After a restart of ede no session connects by itself.
- ede never remembers a key's passphrase, a one-time code or the password of a jump
  host.
- Extended attributes and security labels are not kept by a save.
- A save does not write over a file that changed since you opened it. The exceptions are
  **[Overwrite]** for [edits kept over a restart](#edits-kept-when-you-quit), and a
  change that comes in the moment of the swap.

### Files over HTTP(S)

ede can open `http://` and `https://` addresses read-only. The feature is off
until you turn on **Open HTTP(S) addresses** and list **Allowed domains** under
**Settings → Remote → HTTP**. Then type the address into **Menu → File → Open
Remote…**, or pass it as an argument; arguments starting with `http://` or
`https://` are addresses, and a `./` prefix keeps such a name local. They open
after the files of this computer once settings have loaded. In a session on a server, too, the
page is fetched from this computer: `http://localhost` is this computer there.

The tab of such an address is a **remote tab**. It is marked `@` in the tab strip and the Tabs pane. Its text is
read-only, searchable, and highlighted from the URL's file name, or from the
response Content-Type when the name is not recognized. The status bar shows
`Remote | Downloaded · N bytes · read-only` when the download ends. Tab
Details lists the URL, each redirect, the HTTP status, the Content-Type, and
the certificate state. A download holds a live-source slot only while it
runs.

A remote tab shows **[Refresh] [Poll: On]** at the top right of the editor, on
the line under the tabs; windows narrower than 40 columns hide them. Refresh
checks the URL once, even with Poll off. Poll checks it again and again, each
check starting the set delay after the previous one finished, so a tab never
has more than one request running. Turn polling on with **Poll remote tabs**
under **Settings → Remote → HTTP**; it is off by default, and **Poll delay** accepts
10–10,000 seconds (default 60). While it is on, new remote tabs start with
Poll on and each tab can turn its own Poll off. Turning the setting off turns
Poll off in every tab, and turning it back on leaves each tab off until you
turn it on again. A new delay applies to every open tab. Poll and Refresh are
also in Tab Details and the **Streams** menu (**Poll Remote Tab**, **Refresh
Now**).

To edit a file opened over HTTP(S), save a copy of it: **Save** (Ctrl+S) or
**Save As** (F4) on its tab opens the file browser where Save As starts with
no file name filled in, on the computer that the session has the files of.
Like every Save As, it only creates a new file. The copy holds the downloaded
bytes unchanged, and the tab, in the same place, becomes that editable file:
polling stops and the session restores the file. Saving waits until the
download and any check have finished; a download that failed part-way can be
saved, under the title **Save partial download as**. **Export Retained Copy**
writes the same bytes to a new file and keeps the remote tab.

Each check sends the `ETag` and `Last-Modified` validators from the copy shown
to the server that issued them.
A `304 Not Modified` answer, or a body identical to the text shown, leaves the
tab as it is: `Remote | Checked HH:MM:SS · unchanged · N bytes · read-only`. A
changed body replaces the text in one step, keeps the top line, and clears the
selection: `Remote | Updated HH:MM:SS · N bytes · read-only`. A failed check
keeps the text, shows `Remote | Check failed HH:MM:SS · reason`, and polling
carries on. Checks share the four live-source slots with downloads, Stdin, and
followers; a check that finds none free shows **Poll: Waiting** and
`Remote | Waiting for a free live slot` until one frees up.

Remote tabs come back after ede restarts. ede keeps the last complete body of
each remote tab (up to 2 GiB) in its recovery store, and the next window that
opens the session shows that copy with Poll off and
`Remote | Cached copy · saved YYYY-MM-DD HH:MM · read-only`. Nothing is
fetched until you press Refresh or turn Poll on. Closing the tab deletes its
copy, and Quit does not ask about remote tabs that will come back. Stdin and
followed files are not restored. On exit, ede waits up to 200 ms for stdin,
followed files and downloads to stop and remove their working files, which are
in the profile directory (see [Storage and architecture](#storage-and-architecture)).
One still blocked reading, such as a stalled download, may leave its folder
behind until ede starts again.

As with a live tab, other windows of the session show a remote tab without its
text, and cannot close it while the window that opened it is running.

HTTPS certificates are checked against the operating system's trust store
only; ede bundles, stores, and remembers no certificates. A domain in **Allowed domains** also allows
its subdomains (`example.com` allows `api.example.com`, not
`badexample.com`); an empty list allows nothing. Redirects are followed up to
**Max redirects** (default 5), and every hop must use an enabled protocol, stay
within the allowed domains, and not drop from HTTPS to HTTP. **Redirects may
leave allowed domains** and **Allow HTTPS-to-HTTP redirects** relax those two
checks; both are off by default. Only `200 OK` responses open. Proxies follow
`HTTPS_PROXY`, `HTTP_PROXY`, and `NO_PROXY`. URLs with a user name or password
are rejected. Internationalised host names, in URLs and in **Allowed domains**,
are converted to their `xn--` form.

For servers with a self-signed or otherwise untrusted certificate, like
`curl -k` but limited to chosen hosts, turn on **Skip SSL Verification** under
**Settings → Remote → HTTP → SSL** and list the hosts in **Only for these
domains**. Both are off and empty by default, and an empty list skips nothing.
A listed domain also covers its subdomains, by the same rules as **Allowed
domains**; the list does not allow a host by itself. For those hosts the
connection is still encrypted and the server's handshake signature is still
checked against the certificate it presents; only the certificate itself
(issuer, dates, and name) is not validated. Each connection is judged by its
own host, so a redirect to a host that is not listed is checked normally, and
an HTTPS proxy's own certificate is always checked. A
tab that skipped a check shows `Remote | Certificate not verified | …` in the
status bar, and Tab Details names the hosts that were not verified. The tab
strip does not change.

Opening validates a private UTF-8 snapshot in the background. Its initial preview
is read-only; Escape cancels preparation. Clicks and typing in the document are
not applied until the status row says Ready; until then the status row adds
`Input ignored until Ready`. Once ready, files remain editable
regardless of total size. Lines do not wrap; horizontal scrolling follows the
caret. Enter uses the document's first LF or CRLF, or the configured default if
the document has no line endings. Tab inserts a
literal tab, and existing bytes are not normalized. Unsupported encodings and
binary data report errors in an alert. **Dismiss** closes the alert and leaves
the failed tab, marked `!`; **Close Tab** also closes that tab. Tab Details
for a `!` tab, such as one whose file was deleted, offers **Close Tab** too.

## Controls

| Action | Portable shortcut | Additional shortcut when Cmd is delivered |
| --- | --- | --- |
| New / Open | Ctrl+N / Ctrl+O | Cmd+N / Cmd+O |
| Previous / next tab | F7 / F8 | Same |
| Close tab | Ctrl+W | Cmd+W |
| Save / Save As | Ctrl+S / F4 | Cmd+S / Cmd+Shift+S |
| [Save All](#save-all) | Shift+F4 | Option+Cmd+S |
| Quit | Ctrl+Q | Cmd+Q |
| Select all | Ctrl+A | Cmd+A |
| Add a caret | Ctrl+click | Same |
| Select next occurrence / skip it / select all occurrences | Ctrl+D / Ctrl+E / Ctrl+L | Same |
| Cut / Copy / internal paste | Ctrl+X / Ctrl+C / Ctrl+V | Cmd+X / Cmd+C / Cmd+V |
| Undo / Redo | Ctrl+Z / Ctrl+Y | Cmd+Z / Cmd+Shift+Z |
| Move / extend selection | Arrows, Home, End, Page Up/Down; Shift extends | Same |
| Document start / end | Ctrl+Home / Ctrl+End | Same |
| Go to line or line:cell | Ctrl+G; `LINE[:CELL]` from 1, or `+N`/`-N` from the caret | Same |
| Find / Find & Replace | Ctrl+F / Ctrl+H | Cmd+F / Shift+Cmd+H |
| Help / actions | F1 / F2 | Same |
| Leave text / previous control | F6 / Shift+F6 | Same |
| Activate / cancel | Enter / Escape | Same |

Buttons and the action menu provide alternatives for shortcuts intercepted by a
terminal. Tab cycles controls in dialogs/help and inserts text in the editor.
Help scrolls with Up/Down or the wheel. **Menu** (F2) opens Actions with categories
on the left and commands on the right. Use Left/Right or Tab to move between
columns, Up/Down to navigate, and Enter to activate. The wheel scrolls the
column under the pointer. Suspend is under **Menu → Help** and in the Help pane.
Resume with the shell's `fg` command.

The status row at the bottom says what became of an action, or why nothing
happened, and keeps saying it at least until your next key or click, unless the
tab has something new to report. Otherwise it shows the state of the tab, such as
`Ready`.

A session can have as many tabs as you like, thousands too. ede loads a tab when you
first show it, and keeps files open, about four each, only for the 12 tabs you used
last and for those with something under way, such as a followed file or a save. The
others sleep on disk until you show them again: unsaved edits, undo history, carets,
selection, and scrolling stay as they were. A file that changed on disk meanwhile is
noticed when you show its tab, and by Find and Replace All. When the system allows no
more open files for the tab you show, that tab reports `Too many open files` and the
others keep working. In one running ede, up to 4,096 tabs can have unsaved changes at
the same time.

New and Open add tabs, and switching restores each tab's caret, selection,
scrolling, and undo history. The Tabs button or **Menu → Tabs → Tabs** opens the
Tabs pane, described below, which lists every tab. **Menu → Tabs → Tab details**
opens details for the active tab. Dividers separate tabs in the strip, where reverse
video marks the active tab. The strip also marks modified (`*`), waiting (`…`), loading
(`↓`), queued save (`⇡`), saving (`↑`), scratch (`~`), and attention (`!`).

**Menu → Tabs → Pin / Unpin Tab** pins the active tab: pinned tabs come first in
the strip and in the Tabs pane, in the order you pinned them. Choose it again to
unpin the tab, which puts it first among the ungrouped tabs, after the pinned
tabs and all groups. A pinned tab has a short heading that starts with `▪` and has
no `×`; **Close tab** still closes it. The pinned headings stay in place while the
rest of the strip scrolls, and take at most half of it. When they do not all fit,
their names shrink, and then `▪+3` stands for the three that are not shown, or `▪15`
for all of them in a narrow window. Click it to open the Tabs pane. Pins belong to
the session, so every window showing it follows, and they are restored on relaunch.
A pinned tab does not move to another session; unpin it first. A saved-version
comparison is private to its window and cannot be pinned or grouped.

A tab is pinned, in one group, or neither. To pin a tab of a group, take it out of
the group first, and unpin a pinned tab before you put it in a group; otherwise the
status row asks for that and nothing changes.

**Menu → Tabs → Add Tab to Group** puts the active tab in a named group. Choose a
group with Up/Down and press Enter, double-click it, or click **Add Here**. To
make a new group, highlight **+ New Group** and type a name of up to 24 cells. No
two groups of a session have the same name, whatever its case, and `Pinned` is
reserved; the dialog says under the field what is wrong with a name. The group gets
a random color that no other group has while one is free. Groups
follow the pinned tabs in the strip and in the Tabs pane, each with its tabs
side by side, and belong to the session as pins do. **Remove Tab from Group**
takes the active tab out and puts it first among the ungrouped tabs. A group
disappears with its last tab.

In the strip, each group's tabs follow a chip with the group's name on its
color, such as ` Docs ▸ `, and the line under them has the same color. Click the
chip to collapse the group: the chip then stands for its tabs, as in
` Docs 3 ▾ `, with `!` or `*` when one of them needs attention or is modified.
Click it again to expand the group; the active tab stays the same.
**Menu → Tabs → Collapse Tab Group** collapses the active tab's group. When that
hides the active tab, the next visible tab is shown. Previous and Next Tab (F7
and F8) skip collapsed groups; opening one of their tabs from the Tabs pane, or
its file, expands the group. When every tab is in a collapsed group, the window
offers **Open File** and **New Scratch** as an empty session does, and expanding a
group shows its first tab. Each window collapses groups for itself. A window that
opens the session later, also after a relaunch, starts with the groups collapsed as
in the window that last changed them.

From the keyboard, Shift+Tab moves from the text to the controls around it. Tab and
Shift+Tab then go through them, the chips and `▪+3` included, and Enter or Space
works like a click.

**Close Tabs to the Left** and **Close Tabs to the Right** close the tabs on one
side of the active tab, but only in its own part of the strip: from a grouped
tab, tabs of the same group, and otherwise ungrouped tabs. Pinned tabs are never
closed this way. Unsaved tabs ask first, as they do when you close tabs from the
Tabs pane. A tab stays open while another window has unsaved work in it or reads
it as a live or remote tab; ede closes the others and then names it.

Tab headings show up to 30 cells; longer names end in `…`. When tabs do not
all fit, headings shrink to 16 cells, and group names to 8, before any tab is
hidden. Arrows with
counts, such as `‹2` and `3›`, show how many tabs are hidden on each side.
The tabs of a hidden collapsed group count too. Dividers mark both sides of
every tab heading and separate the strip from the header buttons; `║` ends the
pinned tabs. Click an arrow, or turn the mouse wheel over the strip, to scroll
it one tab or collapsed group at a time without switching tabs. Switching tabs
brings the active tab back into view.

Right-click a tab heading or a group's chip for a menu of what applies to it: pin
or unpin the tab, put it in a group or take it out, close it, or close the tabs on
one side of it in its own part of the strip; collapse, rename, ungroup or close the
group. The menu acts on what you clicked, and the active tab stays active unless
you close it or collapse its group. **Menu → Tabs → Tab Context Menu** opens the
menu of the active tab. In iTerm2, right-clicks need the setting described for the
folder panel.

The **Tabs pane** lists the pinned tabs, each group with its tabs, and then the
ungrouped tabs. ` · active` follows the name of the active tab. Move the
highlight with the arrow keys, Page Up, Page Down, Home and End, or with a
click. Enter or a double-click on a tab switches to it. Escape or **Back**
closes the pane.

Type in the pane to filter it. The **Filter** field at the top takes the text, and
the list keeps the tabs whose name contains it, whatever its case, and all tabs of a
group whose name does. `12 of 2,000 tabs` beside the field says how many are shown.
Up and Down move the highlight from the field too, and Enter switches to the
highlighted tab. Escape clears the filter first, and closes the pane when there is
none. In Multi Select, tabs you checked stay checked while the filter hides them, and
**Select All** checks the tabs that are shown.

The bottom border names what the buttons act on, and only the buttons that
apply are shown:

- On a tab: **Details**, **Pin** or **Unpin**, **Add to Group**, **Ungroup**,
  **Move to Session** and **Close**.
- On a group: **Rename Group**, **Ungroup All**, **Move to Session** and
  **Close Group**.
- On **Pinned**: **Unpin All** and **Close Pinned**.

A right-click on a row, or Shift+F10 in the list for the highlighted one, opens a
menu. It has these actions, but for a tab neither **Details** nor **Move to
Session**. Instead it can also close the tabs to the left or right of the tab,
unless a filter is set.
Where Shift+F10 does not arrive, as in GNOME Terminal, Ptyxis, Xfce Terminal and
in tmux in macOS's Terminal.app, bind another key to `tab_context_menu` in the
`dialog` context.

To act on several tabs at once, turn on **Multi Select**, or press Space on a
row. Every row then has a checkbox. Space, Enter or a click checks a tab, and on
a group or **Pinned** all its tabs. **Select All** and **Clear Selection** include
rows outside the visible list. The buttons act on the checked tabs only, and
nothing switches tabs until you turn **Multi Select** off, which clears the
checks. A right-click on a checked tab, or Shift+F10 in the list, opens the same
actions as a menu for all the checked tabs. Narrow windows shorten the button
labels.

Closing several tabs goes through them in order with the normal close checks. An
unsaved tab asks Save / Discard / Cancel and shows progress such as
`Close 2 of 3`. Cancel stops there: that tab and the later ones stay open, and
you are back in the pane with them still checked. If a save fails, dismissing the
error returns there too.

**Move to Session** transfers tabs. Choose another session and press Enter,
double-click its name, or click **Move Here**. Escape, **Back**, and an outside
click return to the pane as it was.

Moved tabs appear at the end of the destination in their original order. Pinned
tabs never move, and a grouped tab moves only with its group; when the selection
has any, nothing moves and the status row says how many to unpin or ungroup.

To move a whole group, turn **Multi Select** off, highlight the group's own row
and click **Move to Session**. The group comes last among the groups of the
destination, expanded and with its tabs in order. When a group there already has
its name, `Docs` arrives as `Docs (2)`, with a long name cut to make room, and the
status row says so. When its color is taken, it gets a random color that no other
group there has while one is free. If another window changes the group while you
choose, nothing moves; choose the session again to move the group as it is now. A
group with a Stdin tab or a follower cannot move until you take that tab out of
it.

You stay in the source session. Switch sessions to resume editing with your
selection and Undo history intact. Moving a file leaves unsaved changes in this
window until you save. A duplicate path, Stdin tab or follower, private comparison,
or unresolved work in another window can block the entire move.

To remove a session for good, highlight it in **Sessions** and choose **Close Session**
(**Close** in narrow windows).
`default` is permanent. The dialog counts the session's scratches, including
empty ones and those in Recovery, and warns how many other windows will switch
to `default`. Cancel is selected initially. A session with scratches offers:

- **Discard All** asks for a second confirmation, then retires every scratch.
  Named files stay on disk.
- **Save Individually** opens Save As for each scratch in order, showing
  progress such as `2 of 4`. Each saved scratch becomes a named file. Canceling
  or a failed save keeps the session open with the remaining scratches; files
  already saved stay on disk. A session on a server that is not connected does not
  offer it.
- **Move All** moves every scratch, including those in Recovery, to another
  session you choose. They arrive at its end, neither pinned nor in a group.

Unsaved named files in this window ask Save / Discard / Cancel first, and **Save All**
settles them [together](#save-all-when-you-quit-or-close-a-session). Unsaved
work, a running save, or a live or remote tab in another window blocks the close
until it is resolved there. A **Save All** that is still running in the session has to
end first. Other windows viewing the session switch to `default`
only after the close succeeds and show which session closed. A later session
can reuse the closed session's number.

### Line numbers

A gutter at the left of the document shows each row's line number. Numbers
are dim, in the terminal's own text color, and the caret's line number is
bold. The gutter is at least three digits and a blank column wide, so the
text shifts right by one column only when a document reaches line 1,000 (and
10,000, and so on). It stays put while long lines scroll sideways, and it hides
while fewer than 20 text columns would remain beside it, for example at 40
columns with the folder panel widened to half the window. A large file's
preview numbers its rows while it loads. In stdin, Follow and remote tabs the
numbers count the lines ede has retained: a followed file is read from its
start, so they match the file until it is truncated or rewritten, and lines
after that continue the count.

**Settings → Editor** groups **Show line numbers** (default On) and
**Numbering** under **Line numbers**. **Absolute** numbers every row.
**Relative** shows the caret's own line number, bold and left-aligned, and the
distance from the caret on every other row, as neovim's `number` and
`relativenumber` do together. In `config.toml`:

```toml
[editor]
line_numbers = false
line_number_style = "relative"
```

ede writes `line_numbers` only when numbers are off and `line_number_style`
only when it is `relative`; returning to a default removes the key. ede 0.3.0
and older reject a `config.toml` that sets either key.

**Menu → Settings → Toggle line numbers** (`toggle_line_numbers`, unbound by
default) shows or hides the gutter in this window at once and saves the change
to `config.toml`. If a settings read or write is running, the save waits for it,
and the latest toggle wins. When the change cannot be saved, it stays in this
window: the status row says `not saved (read-only)` with `--safe-config` or no
config directory, and `unsaved (see Settings)` otherwise, with the reason in
Settings. Settings then shows the window's own state, as in
`Show line numbers · On (this window: Off)`. Saving or reloading Settings with
a different value replaces it.

Click a line number to select that line, as a triple-click does; drag over the
numbers to select whole lines, and Shift-click or Alt-click a number to extend
the selection to whole lines. Copying in ede never includes the numbers.
Terminal-native selection copies what is on screen, so toggle the numbers off
first.

**Go To** (Ctrl+G) opens a small box at the bottom right of the document. Its
title shows the document's lines, as in `Go to [±]line[:[±]cell] · 1–201`. Enter
or **[Go]** moves; Escape, **[×]** or a click outside closes it. Each part is a
number from 1 or a signed offset from the caret, and either part may be left
out:

| Input | Moves to |
| --- | --- |
| `40` | line 40, cell 1 |
| `40:10` / `40:+3` | line 40, cell 10 / three cells right of the caret's cell |
| `+5` / `-5` | five lines down or up, keeping the column as Up and Down do |
| `+5:10` / `+5:-3` | five lines down, cell 10 / three cells left of the caret's cell |
| `:10` / `:+10` | the caret's line, cell 10 / ten cells right |

A line that does not exist keeps the box open with `Last line is 201`,
`Only 19 lines above` or `No lines below`. A cell past the line's end stops at
the end, and one before cell 1 at cell 1; cells are screen cells, as in the
status row's `Col`. A target off screen lands about 80% down the window when it
is below the view, and about 20% down when it is above.

**Find** and **Find & Replace** open at the bottom right of the editor with
matches above the form. **Settings → Editor → Find match rows** controls the
list height in both windows, from 1 to 10 rows (default 3). Short terminals can
show fewer rows. In `config.toml`, set `find_match_rows` under `[editor]`.

Enter the query and press Enter or click **Find** to select the first match and
focus the results. Expand **Options** with a click, Enter, or Right to change
**Match case**, **Match Whole Word**, or the search
scope. **Current tab** searches the active tab. **Current session** searches
every tab in the session, on its unsaved text, and leaves tabs that sleep or were
not loaded yet as they are. Where a tab has no unsaved changes and another program
has changed its file on this computer, the new text is searched. A tab of a file on a
server is searched in the text that it had when you last showed it. In a folder
session it also searches the folder's files that are not open, in tree order after
the tabs:
anything named `.git` (the folder, or the pointer file of a linked worktree or
submodule), binary files, files over 16 MiB, files that are not UTF-8 text and,
while **Show hidden files** is off, hidden files are skipped, and the walk
stops after 100,000 files. Results appear as they are found; the status shows
`Searching N files…`, and **Cancel search** or Escape stops the walk and keeps
what it found. Selecting a result from an unopened file opens it in the session
at the match. A folder on a server is searched as well (see
[Searching a folder on a server](#searching-a-folder-on-a-server)). Queries are
literal, with optional Unicode case folding. Fields accept up to 4096 UTF-8 bytes, including pasted Tab, LF and CRLF.
The expanded options also insert those characters directly. Portable Backspace
uses DEL (`0x7f`). In every text field, Backspace removes one whole displayed
character, such as a letter with its combining accent.
Ctrl+H (`0x08`) opens Find & Replace.

Use Tab or Shift+Tab to switch between the form and results. Use Up and Down
to navigate the focused section, including every expanded option in the form.
Click a result or use the arrow keys in the list to jump to its exact match.
Page Up, Page Down, Home and End browse the list. The mouse wheel scrolls it
without moving the caret. F6 returns to editor text. **Previous** and **Next**
wrap through live matches in open tabs. **Summary** opens Search Details with
per-tab and per-file counts, outcomes, and how many files were skipped and why.

**Replace All** asks for confirmation first, with **Cancel** focused. Across the
Current session of a folder session it counts first, for example `Replace 42
matches in 3 tabs and 7 unopened files?`, then opens each affected file as a
tab with the change unsaved, one Undo step per file. Nothing is written to disk
until you save. If more than 4,096 tabs would have unsaved changes then, nothing is
changed: ede reports `Too many files` with how many more can have some, so save tabs
or narrow the search first. **Cancel search** or Escape stops between two tabs, and
those that were already changed stay changed. When the search stopped at its
100,000-file limit, the confirmation says so: files past the limit are not changed.
Neither is a tab that the search could not read; **Summary** names it, and the next
**Find** looks at it again.

Click the blue **`−`** to collapse either window into its title row and return
to the editor. The editor status bar shows progress or the match count. Click
the blue **`+`** or press Ctrl+F / Cmd+F to reopen the window with its results.
In the form, press Up from the first row to reach Minimize and Close, then use Left or
Right to choose and Enter to activate. The red **`×`** cancels and closes
either view. While the window is expanded, Escape cancels active work or
closes the idle window.

**Replace Next** reveals a match before changing it and advances without
wrapping. **Replace All** confirms the scope with Cancel focused. **Replaced**
and **Removed** mark the latest committed changes in the result list until
the next **Find**, which lists only current matches. Each
changed document gets one Undo step, and saving remains a separate action.
Search navigation clears ordinary selection and keeps the
caret on a grapheme boundary. The exact-match highlight shows the replacement
range.

#### Searching a folder on a server

In the session of a server's folder, **Current session** searches the open tabs and
then the files of that folder that are not open. The same files are left out as on
this computer, and **Replace All** works in the same way: it opens the affected files
as tabs with the change unsaved, and writes nothing to the server until you save.

So that not every file has to come over the connection, the server's own `find` and
`grep` first pick the files that can have a match (`Searching on web1…`). ede reads
only those and searches them itself, so a match is the same thing everywhere. Every
file is read (`Searching N files on web1 (reading each file)…`), which can take long
in a large folder, when

- the login allows only file transfer, or the server has no `find` or no `grep` that
  can do this in the opened folder (those of GNU, BSD, macOS and BusyBox can),
- **Match case** is off and the query has a letter outside ASCII, such as `é`, for
  which `grep` does not know the capital letter.

**Summary** says whether the files were picked or all read, how many folders or files could not be read,
and when the search is not complete: after 100,000 files with a possible match (or as
many links to folders), or because a program on the server was ended or failed. **Cancel search**, Escape and leaving
ede end the programs on the server.

ede needs the connection for this. Without it only the open tabs are searched, and
**Summary** says `Files that are not open were not searched: not connected to web1`.
When it drops during a search, what was found stays.

There are three differences from a folder on this computer:

- The server follows a chain of links of any length, and ede on this computer at most
  three. A file behind a longer chain is found only on a server.
- A file with two names (hard links) is searched under both on a server, because the
  server does not say that they are one file.
- **Summary** counts the files that were left out only among those that ede has read,
  not among those that `grep` passed over.

### File dialogs, mouse and selection

Open and Follow File start in the active file's parent or the launch directory.
In Open, **Open Folder** (compact **Folder** or **Dir**) opens the folder typed
in Path, else the highlighted folder, else the folder being browsed. Save As
starts in the opened folder in a folder session (unless that folder is missing),
in the folder of the tab's file in another session on a server, and in the
launch directory otherwise. Export Retained Copy starts in the launch directory, and
in a session on a server in the folder of the followed file. Follow Remote File
starts like Open Remote.
Arrows, the wheel, and clicks select a row and fill the Path field. Enter or
double-click a directory to browse it. **Up** at the bottom left opens the
parent directory, and the primary button and **Cancel** sit at the bottom right.
A directory with more than 128 entries shows **‹ Prev** and **Next ›** on the
line above the Path field (compact **‹** and **›** buttons at the smallest
size). The top row of the dialog shows errors on a red bar and notes such as
Export's extent.

The Path field colors what each part names: `/` separators are orange,
existing directories blue, and an existing file green in Open and Follow.
A missing or unusable part, and everything after it, is red, as is an existing
file chosen as a Save As or Export destination. A partial name that still has
matches, and a new destination name, stay uncolored. Click a blue directory,
or the leading `/`, to browse it; clicks elsewhere place the caret.

Type or paste to edit the displayed path. Use Ctrl+A to replace it or enter
an absolute path starting with `/` or `~` at the end of a path supplied by the
picker. Relative paths start from the last directory you explicitly entered.
Spaces are literal, and `~` and `~/` resolve to your home directory. The listing
previews your input as you edit. Tab in the Path field completes the current
component from matching names, including hidden entries. F6 and Shift+F6 move
between controls. Press Enter to submit the path or selected row.

Click to place the caret or drag to select. Double-click a word to select it,
including any internal hyphens and underscores. Triple-click to select the
logical line, including indentation and trailing spaces up to the line ending.
Dragging beyond the text area autoscrolls while the terminal continues reporting
pointer events.

To select across pages, click the first endpoint, scroll with the wheel, and
Shift-click the other endpoint. Use Alt-click in Ptyxis and Windows Terminal,
which reserve Shift-click for terminal selection. Repeat the modified click to
adjust that endpoint while keeping the first one fixed. The wheel scrolls the
view without moving the caret. **Menu → Settings → Toggle mouse
capture** pauses capture for terminal-native selection; F2 gives a keyboard route
to turn it back on. Native-selection modifiers depend on the terminal; use tmux's
copy mode inside tmux.

With mouse capture enabled, click outside a pane to dismiss it. This includes
the Find and Find & Replace windows. The click leaves the editor caret and
underlying controls alone. Confirmations and guarded Save As require an explicit choice.
A double-click answers one question at most: its second click does nothing to a
button or tab that has only just come up under the pointer, nor to a button for
the row that the first one chose. Click a tab name in the header to switch or
its × to close that tab; quick clicks on a × close one tab after another. Each
close uses the same save and discard checks as keyboard Close Tab.

### Multiple carets

Ctrl+click in the text adds a caret, and Ctrl+click on a caret or inside a
selection removes it again. Every caret then moves and edits together:

- Arrow keys, Home, End, Page Up and Page Down move each caret, and Shift
  extends each selection. A caret crosses to the next or previous line at a
  line edge and stops at the start or end of the document. Carets that meet
  become one.
- Typing, Enter, Tab, Backspace and Delete act at every caret. One keystroke
  is one undo step, and Undo brings every caret back.
- Copy and Cut join the selections top to bottom, one per line. Paste gives
  each caret one clipboard line when there are as many lines as carets;
  otherwise every caret receives the whole clipboard.

The most recent caret keeps the terminal cursor and the others are drawn in
reverse video. The status row counts them, as in `Ln 12, Col 8 · 3 carets`.
Escape returns to one caret, and a second Escape clears its selection. A
plain click, Select All, Go To, Find and Replace also return to one caret. Each
tab keeps its carets while the window is open; only the main caret is restored
after a restart. A tab can hold 1,000 carets.

Terminals differ in which modified clicks they pass on, so **Settings → Editor
→ Add-caret click** offers **Ctrl**, **Ctrl+Alt**, **Alt** and **Off**, saved
as `add_caret_click` under `[editor]` (`"ctrl"`, `"ctrl+alt"`, `"alt"` or
`"off"`). Shift-click and Alt-click keep extending the selection unless **Alt**
is chosen. In iTerm2, enable **Settings → Pointer → Ctrl-click reported to
apps**; iTerm2 uses Option to bypass mouse reporting, so the Alt choices do not
reach ede there. xterm keeps plain Ctrl+click for its own menus, so choose
**Ctrl+Alt** in xterm.

### Occurrences

Ctrl+D selects the word under the caret. Press it again to add the next
occurrence of that word, and keep pressing to add more; the search continues
from the top after the last one, and `No more occurrences` shows when every
one is selected. Started from a bare caret, Ctrl+D matches whole words only.
Started from text you selected yourself, including a single space, it matches
that text anywhere. Matching is always case-sensitive. A word is a run of
letters, digits and underscores.

Ctrl+E skips: it drops the occurrence just added and takes the next one.
Ctrl+L selects every occurrence in the document at once, up to 1,000. The
selected occurrences are ordinary carets: Left or Right puts a caret at the
start or end of each, and typing replaces them all.

When exactly one word is selected, its other occurrences on screen are
underlined, and the one Ctrl+D would take next is also bold when it is in
view below the selection. Only whole-word occurrences are underlined.
**Settings → Editor → Highlight occurrences** turns the underlines off, saved
as `occurrence_hints = false` under `[editor]`.

Ctrl+D, Ctrl+E and Ctrl+L can be changed under **Settings → Keyboard
Shortcuts**, and are listed in **Menu → Edit**. A configuration that already
uses one of them for another command keeps its own binding, and the new command
is left without a key. Focus Folder Panel moved from Ctrl+E to Ctrl+T in 0.3.2;
a configuration that sets it to Ctrl+E explicitly keeps it there.

ede writes `add_caret_click` and `occurrence_hints` only when they differ from
their defaults, and removes them when they return to it. ede 0.3.1 and older
reject a `config.toml` that sets either key or binds one of the three new
commands, and fall back to their defaults with a warning.

Copy retains the full selection in the window, including text outside the
viewport. Each window keeps its own copied text across session switches. Copy and Cut use the desktop clipboard in an identified local GUI
session. Cut waits for the desktop handoff before deleting the selection.
Ctrl+V reads the current desktop clipboard on that route. Empty or unreadable
clipboard data leaves the document intact.

When ede itself runs over SSH, in tmux, over another remote transport or in a session
that it cannot identify, it uses OSC 52 for system copies and its retained selection
for Ctrl+V. Files that ede has open on a server change nothing here. The limit for
these copies is
10 MB by default. In **Settings → Clipboard**, enter a positive whole number
and pick KB, MB, or GB from the dropdown beside it. The units are decimal and
the limit counts UTF-8 bytes before encoding. Over-limit selections stay
available for Paste in ede. A sent request means ede handed it to the tty or
tmux. Your terminal can impose its own limit.
If the terminal stops accepting a copy part way through, ede waits up to 1
second for progress and 10 seconds in all, then ends the partial copy with CAN
and ST so the terminal leaves it, and keeps running. The text stays available
for Paste in ede and the status row reports `Terminal copy failed: terminal not
keeping up`. A terminal that ignores CAN inside a clipboard sequence may still
end the copy at ST and apply its partial text to the clipboard.
The Ubuntu desktop route uses X11 CLIPBOARD through Xorg or through the GNOME
Wayland session's Xwayland clipboard bridge.

The terminal's own Paste command sends client text through bracketed paste.
All document pastes convert LF, CRLF, and standalone CR to the line ending
Enter would insert. The document's first line ending takes precedence. For a
new or open document with no LF or CRLF, **Settings → Editor → Default line
ending** selects LF or CRLF, with LF as the default. The change applies as soon
as you save Settings. In `config.toml`, use `default_line_ending = "lf"` or
`"crlf"` under `[editor]`.
**Menu → Tabs → Tab details** shows the line ending the tab will use.
For example, on macOS Cmd+V typically belongs to the terminal. All paste paths
support large contents using disk staging. A paste commits as one undoable edit
or leaves the document unchanged on validation, staging, space, or pre-commit
cancellation failure. Bytes within bracketed paste are always data, including
Escape. While the status shows `Receiving paste`, run the displayed `kill -USR1 PID` command
from another shell on the editor host to cancel reception. The reader discards
the rest of that frame through its closing marker. Escape can cancel an admitted
paste before it commits once the terminal has sent the closing marker.

Set `clipboard.mode = "internal"` under `[clipboard]` to keep editor clipboard
operations private. The legacy `copy_to_system = false` and `--safe-config`
also select private operation. A missing setting, legacy `"system"` or
`"both"`, or `copy_to_system = true` select automatic routing.

For iTerm2, check its clipboard write permission. In the default tmux
`set-clipboard external` mode, ede asks tmux 3.4 or later to copy through the
single writable client with its pane active. If several clients match, detach
the extras or enable **Copy to all tmux clients** under **Settings → Clipboard**.
This setting can send copied or cut text to other computers with that pane
active. It excludes read-only, control-mode, independent-focus, suspended, and
other-user clients. **tmux clipboard timeout** defaults to 2 seconds and covers discovery
and all handoffs for one copy. Its unit dropdown accepts seconds or milliseconds.
`set-clipboard on` uses normal OSC 52 forwarding.
`set-clipboard off` keeps the copy in ede. When the terminal path cannot accept OSC 52,
use ede's internal clipboard, terminal-native selection with mouse capture
paused, or tmux copy mode. See the
[iTerm2 clipboard settings](https://iterm2.com/documentation-preferences-general.html)
and [tmux clipboard documentation](https://github.com/tmux/tmux/wiki/Clipboard).

The Clipboard settings can also be set in `config.toml`:

```toml
[clipboard]
remote_copy_limit = 10
remote_copy_unit = "MB"
tmux_timeout = 2
tmux_timeout_unit = "s"
tmux_copy_all = false
```

When clipboard writes are unavailable in Apple Terminal, you can copy text
visible on screen using terminal-native selection. Turn line numbers off with
**Menu → Settings → Toggle line numbers** if you do not want them copied. Press
**F2** and toggle mouse capture off, drag to select the text, and press **Option+Shift+Cmd+C** to copy
plain text. Toggle capture back on to restore clicks in ede. Apple Terminal also
offers **View → Allow Mouse Reporting**. Use **Cmd+V** or **Edit → Paste** to send
Mac clipboard text into ede.

Save As creates a new destination; it does not overwrite an existing path. Normal
Save checks the previously acknowledged destination for external changes. If the
file changed on disk, Save stops with `NAME changed on disk. Your edits are
still in this Tab.` **Keep Editing** returns to the tab. **Open Saved Version**
opens the disk version in a separate read-only tab for comparison. **Save As**
writes your edits to a new file. When the file is gone, Save stops as well and
offers only **Save As**. Editing can continue during saving; a save of older
content leaves newer edits unsaved.
Close protects every scratch, including empty ones, with Save / Discard / Cancel
and Cancel selected initially. Quit automatically retains scratches and checks
modified named tabs in tab order. Canceling a later prompt cancels Quit. When a session
has more than one of them, the prompt offers
[Save All](#save-all-when-you-quit-or-close-a-session) too. For a file on a server that
is not connected, Quit offers to [keep the edits](#edits-kept-when-you-quit) on this
computer.
An uncertain save explicitly reports that the destination may have changed.

Scratches checkpoint every five seconds and flush their final contents on normal
Quit. Relaunch restores text, tab order, active scratch, caret, selection, and
viewport with fresh undo history. Windows using the same profile share session
membership and published contents. Each window keeps its own active tab, caret,
and selection. If two windows edit the same scratch version, the first
checkpoint wins. The other window can keep its edits, retain a separate scratch,
or save a copy. Excess retained scratches remain in **Menu → File → Recovery**.
A crash restores the last complete checkpoint. When its terminal is closed, ede stores
the scratches once more before it ends. Files with a name are backed up in another way:
see [Unsaved edits after a crash](#unsaved-edits-after-a-crash).

Recovery state lives in `$HOME/Library/Application Support/ede` on macOS, or
`$XDG_STATE_HOME/ede` on Linux (falling back to `$HOME/.local/state/ede`). Set an
absolute `EDE_STATE_DIR` to use another profile. ede also keeps its working copies
of open files there while it runs, so that disk needs room for them. Use a profile on
one computer at a time: when your home folder is on a network disk that several
computers share, set `EDE_STATE_DIR` to another folder on each of them. Unusable
state or a damaged or truncated catalog stops startup with a diagnostic that names
the profile directory; the existing data is left untouched. Failed objects remain
listed with their location and error so they can be repaired and retried.
Persistence errors offer Retry, Save As, and Cancel; failed Close retries Close.
Tab details keeps the checkpoint status and unresolved error visible.

When you upgrade, quit every window of the older version first. ede does not start
while ede 0.4.x or older has the same profile open, and says so. While the new version
runs, older ones do not open the profile: they report `Unsupported recovery catalog`
and leave the data in place. They can open it again once every window of the new
version has quit. After a crash, start the new version and quit it once more first. As
long as it keeps [unsaved edits](#unsaved-edits-after-a-crash) from a crash or a quit,
older versions report `Unknown session tab kind` or `Unsupported recovery catalog` and
change nothing: save or discard those edits, then quit.
A profile that has a [session on a server](#login-and-connection) stays closed to them
until you close that session.
ede 0.4.x accepts at most 150 tabs in a session. If one has more, it reports `Session
has too many ordinary tabs` and leaves the data in place. To go back to it, start the
new version again, close tabs or move some to other sessions until none has more than
150, and quit.

ede 0.3.x cannot open a profile that has pinned tabs, groups or a session with more
than 64 tabs: it reports `Unknown session record kind` or `Session has too many
ordinary tabs` and leaves the data in place.

ede 0.3.x also rejects a `config.toml` that binds one of the commands added for pins,
groups and their menus, and falls back to its defaults with a warning. Those are
`toggle_pin_tab`, `add_tab_to_group`, `remove_tab_from_group`, `collapse_tab_group`,
`close_tabs_to_left`, `close_tabs_to_right` and `tab_context_menu`.

Tabs of files on this computer that have no unsaved changes take over what other
programs save, rename saves too: a tab that is awake does so at once, one that
sleeps when you show it. Local edits and paste reception prevent replacement;
guarded Save still checks for conflicts. Refresh preserves the latest view and
adds one undo step. The undo history of a tab has at most 1,000 steps, of which each typed
letter is one, and 256 MiB. If the previous text exceeds
that budget, refresh resets history and reports it. Missing or invalid sources
leave the last good text intact and retry with backoff. **Menu → File → Retry refresh**
and Tab details provide an immediate retry.

### Save All

**Menu → File → Save All** (Shift+F4, or Option+Cmd+S) saves every tab of the
current session that has unsaved changes, whether you typed them or **Replace All** made
them. It works for files on this computer and on a server. Files without changes are not
written, and other sessions are left alone. If your terminal sends neither shortcut, use
the menu, or choose another one in **Settings**.

Each save checks what a normal **Save** checks. A tab that needs your decision stays
as it is, with its unsaved changes, and ede lists it when the others are saved:

```text
Saved 10 files. 3 Tabs were not saved:
  config.toml — changed on disk
  notes.txt — Permission denied (os error 13)
  Untitled 2 — no file name yet
 [Show Tab]  >Close<
```

Choose a row and **[Show Tab]**, or double-click it, to go to that tab. **Save** there
asks what it always asks. The list can open while you type: it takes keys only once you
have paused for half a second, so that nothing goes to a tab where you did not want it.
When only tabs without a file name are left, the status row names them and no list opens.

- ede saves one tab after the other, first the one on screen. You can go on typing.
  Each file gets the text that its tab has when its turn comes; what you type into a
  tab after that stays unsaved.
- The status row counts along (`Save All: 12 of 300 saved`). **Escape** in the text
  stops it after the file that is being saved. What is saved stays saved.
- After **Replace All**, Save All waits until everything is replaced.
- When a server is away, Save All
  [waits for it](#when-a-connection-drops) and goes on when it is back.

#### Save All when you quit or close a session

Quit and **Close Session** ask about each file with unsaved changes. When a session has
more than one, the questions have **[Save All]**:

```text
Quit — /home/me/site/index.html
Save your changes before continuing? Save All saves the 12 unsaved
files in site.
 [Save]  [Discard]  [Save All]  >Cancel<
```

It saves the files of that session and goes on. When you quit with unsaved files in
several sessions, each session has its own question. A file that you have already
answered with **[Discard]** is not saved. When a file cannot be saved, ede or the
session stays open and shows the list above. **[Cancel]** stops the saving and the quit;
what is saved stays saved. Every button has the same place in all questions of one quit.

Closing several tabs at once asks for each file.

### Unsaved edits after a crash

ede backs up the unsaved changes of every open file, on this computer and on servers,
in all sessions. When ede is killed, the computer crashes or loses its power, or the
terminal window is closed, the next start brings them back:

```text
Restored your unsaved edits to app.conf and 4 other files
```

ede says so when it shows the session with these tabs, for example after `ede app.conf`. A
plain `ede` opens the session `default`, and the status row names the other one:
`Restored unsaved edits to 5 files in the session Session 1`. Choose it in the
**Sessions** pane.

The tabs have their `*` and your text, with the caret where it was. One Undo leads to
the file as it was. **The files themselves are never changed by this**: nothing is
written to them until you save.

- **What a crash can take.** ede backs up five seconds after a change at the latest
  ([`checkpoint_interval_seconds`](#configuration-and-keybindings)), and before each
  save. So the last few seconds of typing can be lost. When the terminal is closed, or
  ede is ended with SIGTERM, it backs up once more first. It has two seconds for that. On
  a slow disk, or with very many files changed just before, they can be too short.
- **Quit is no crash.** It asks about each unsaved file, and what you discard there, or
  when you close a tab or a session, does not come back.
- **Where they are.** In the tab and session where you made them. `ede app.conf` opens
  that session again, as long as the file has not changed. In other cases, and for other
  files that you name with it, the status row names the session:
  `Unsaved edits to app.conf are in the session docs`.
  When their tab is gone, or has other edits by then, they are in a new session,
  `Recovered edits`.
- **With several windows.** When one of them crashes, another one that is open has the
  edits a few seconds later. A tab in which you have typed there keeps its own text, and
  closing it asks about the other one.

ede compares the file with the one that you had edited:

| The file | What happens |
| --- | --- |
| has not changed | You go on, and Save works as usual. |
| already has your text | The tab has nothing to save any more. |
| has changed, is gone or cannot be read | The status row says so. Save writes nothing over it, and offers **[Save As]**, and **[Open Saved Version]** when there still is one. For a file on a server see [below](#edits-kept-when-you-quit). |

**How long they are kept.** Until you save the tab, or save it under another name, or
choose **[Discard]** when you close it or quit. A second crash changes nothing about that.

- Undo alone does not discard them: when you undo them and quit, they are back at the
  next start.
- When you undo them and type something else, your decision about the new text counts for
  them too, whether you save it, discard it or keep it at a quit.
- Closing a tab or a session with such edits asks first, also when you have not looked at
  the tab since the start.

The **Sessions** pane shows how many a session has, such as `2 kept edits`.

The undo history is not kept. The backup needs hardly any disk space, because the text
is already in ede's [working files](#storage-and-architecture). After a crash those of
the unsaved files stay in ede's profile, where only you can read them, until you have
saved or discarded the edits. When the backup does not work, for example because the
disk is full, the status row says `Unsaved edits are not backed up` with the reason, and
ede tries again.

## Configuration and keybindings

ede looks for `config.toml` under `$XDG_CONFIG_HOME/ede` when
`XDG_CONFIG_HOME` is absolute, or under `$HOME/.config/ede` when HOME is
absolute. When you run ede in a terminal on another host, that host's environment
counts.
Configuration is optional. `highlighting.toml` and `queries/` in the same
directory still control custom themes, language rules, and queries.

```toml
[recovery]
checkpoint_interval_seconds = 5

[highlighting]
max_document_bytes = 20971520
max_line_bytes = 65536
parse_timeout_ms = 250

[remote]
enabled = false

[remote.polling]
enabled = false
delay_seconds = 60

[remote.http]
protocols = ["http", "https"]
allowed_domains = ["example.com"]

[remote.http.redirects]
follow = true
max = 5
leave_allowed_domains = false
https_to_http = false

[remote.http.ssl]
skip_verification = false
domains = []

[keybindings.global]
save = ["Ctrl+S", "F9", "Cmd+S"]
reload_settings = []

[keybindings.picker]
activate = ["Enter", "Ctrl+O"]
```

The checkpoint interval accepts 1–3,600 seconds. It is for scratches and for the
backup of [unsaved edits](#unsaved-edits-after-a-crash). Highlighting accepts 1–20,971,520
logical document bytes, 1–65,536 bytes per logical line, and 1–250 ms per
analysis. The example shows the scalar defaults. BOM bytes are excluded from
logical text, and a CRLF's CR does not count toward its line limit.
`delay_seconds` accepts 10–10,000 and `max` accepts 1–20. The `[remote]`
tables show the defaults except `allowed_domains`, which is empty by default;
both domain lists keep the order given, and a repeated domain is rejected. Settings
files from ede 0.2.4, which keep every remote key directly under `[remote]`
(`follow_redirects`, `max_redirects`, `redirects_leave_allowed_domains`,
`redirects_https_to_http`), still load and are rewritten in the new layout
the next time Settings saves. Setting a key in both layouts is rejected.

Every binding list replaces that command's defaults in its context. Leave the
entry out to inherit defaults or set it to `[]` to unbind it. Each entry accepts
up to eight chords. Unrecognized fields, conflicting chords and settings larger
than 64 KiB are rejected together. Workspace contexts are `editor`, `controls`,
`search` and `folder` (the folder panel). They share eligible `global`
bindings. The `picker`, `dialog` and `settings` contexts own input while they
are on top. Keep portable routes
to Actions and Quit, and through each surface's focus, Activate and Cancel.
A `folder` default steps aside for a chord the file gives a `global` command,
so a file written before the panel existed still loads; if that takes the
panel's Cancel, focus or Activate keys, it uses the `controls` keys for them.
A chord the file gives a `folder` command itself must not conflict.

Modifiers are Ctrl, Alt, Shift and Cmd in canonical display order. Modifier and
key names are ASCII case-insensitive. `Super` is accepted as `Cmd`. Supported
keys are modified ASCII letters, digits and Space, plus Escape, Enter, Tab,
Backspace, Delete, Left, Right, Up, Down, Home, End, PageUp, PageDown, and F1–F12.
Plain and Shift-only text keys remain available for typing. Some enhanced keys
depend on terminal delivery. Legacy Ctrl+I is Tab, Ctrl+J and Ctrl+M are Enter,
and byte 08 is Ctrl+H. A Backspace key must send DEL to work as Backspace on the
legacy path. See [Cmd delivery](#cmd-delivery).

Press **F5** or open **Menu → Settings → Settings** with the mouse or keyboard.
Assigning F5 explicitly to another workspace command suppresses
the inherited Settings shortcut until that conflict is removed. Explicit
Settings bindings and unbindings take precedence.

Choose **Editor**, **Highlighting**, **Clipboard**, **Recovery**, **Remote**,
**SSH**, or **Keyboard Shortcuts** in the sidebar. Narrow or short panes use
**Editor**, **Syntax**, **Clip**, **Rec**, **Remote**, **SSH**, and **Keys**
above the list, scrolling with ‹ and › when they do not fit; the sidebar needs
at least 64×10. Use Tab or Shift+Tab to focus the section selectors or rows. Move
between sections with Up/Down in the sidebar and Left/Right in the compact
layout.

**Remote** has two pages, listed under it in the sidebar while it is
selected: **Protocols** (HTTP and HTTPS) and **HTTP**, which groups
**General** (Open HTTP(S) addresses), **Redirects**, **Polling** (Poll remote tabs,
Poll delay), **Allowed Domains** (**Allowed domains (N) ›**), and **SSL**
(**Skip SSL Verification**, **Only for these domains (N) ›**). When the
sidebar has no room for them, the pages appear above the list with ‹ and ›.
Enter or a click flips a toggle or opens a domain list, and Back or Escape
returns from the list; the title shows where you are, as in
**Remote › HTTP › Allowed domains**. Both domain list pages work the same way:
each lists one domain per row under a green **[ + ]**: press it to type a domain,
then Enter or **[Add]** puts it at the top of the list, and Escape or
**[Cancel]** clears the row. Enter on a domain edits it in place with
**[Save]** and **[Cancel]**. A domain's red **[ - ]**, or Delete, asks
**[Delete] [Cancel]** on the same row. Invalid or repeated domains are refused
with a message.

**SSH** has three pages: **Targets**, **Global Options**, and **Connection**.
See [SSH](#ssh).

**Keyboard Shortcuts** expands into groups for the screen or control that has
focus. **App commands** covers workspace actions such as Open file and Open
Settings. **Focused buttons** covers keys such as Enter and Tab when a workspace
button has focus. **While in Settings** covers actions within the Settings pane
itself. When groups appear above the list, use the arrows beside the group name
to change groups.
The **Command** and **Shortcut** columns show each binding. Click a row or press
Enter on it to edit. Type a chord or choose **Capture** and accept the preview.
The binding editor title shows the configuration ID. All sections share one
draft. At 40×8, Reload and Restore Defaults are available from every section
except Keyboard Shortcuts.

The bottom-right **Save** includes the current typed value. **Discard** restores
applied values. **Exit** or an outside click opens a confirmation when the draft
has changes. **Keep Editing** or Escape returns to the draft. **Reload** reads
the file and **Restore Defaults** drafts the bundled values, including removal
of a clipboard opt-out. Changes apply when saved. Settings shows the active
configuration source and diagnostics. Open **Details** when a diagnostic is
truncated. **Menu → Help → About** shows the app version and configuration file path.

Settings saves preserve unrelated TOML and comments. If the file changes
externally, reload it before saving a new draft. Any noncooperating writer can
race the final filesystem check and rename of an existing file. A save reported
as uncertain requires a reload to see what reached disk. **Use defaults for
this session** or Escape bypasses a slow initial load. A rejected initial file
uses defaults and keeps a diagnostic. In both cases ede logs in to no server until
**Reload** has read the file: it does not know its SSH targets, and the name of one could
be another computer. A rejected reload retains the previous settings. Safe mode disables
saving and reloading.

### SSH

ede can keep a list of servers, with the options that the system's `ssh` is to
use for each, and log in to them with that `ssh`.
[Files on a server](#files-on-a-server) says how to open and save files there.

Open **Settings → SSH**. It has three pages:

- **Targets** lists the targets that ede stores and, below them, the hosts of
  your `~/.ssh/config`. **[ + ]** asks for the name of a new target and opens its
  page. A target's red **[ - ]**, or Delete, asks before it deletes the target.
  Enter or a click on a row opens it.
- **Global Options** holds options for every connection.
- **Connection** sets when a silent connection is dropped.

A target's page has a row for the name, host, port, user, key file and jump host
of the target, for the most common `ssh` options, and for its own drop time.
Enter edits a row in place, and an empty value means that it is not set. The name
is what `ssh` is asked for, so a target without a host uses its name as the host,
or the `HostName` that your ssh config has for that name.
**More options (N) ›** lists any other `ssh` option. An option has a key and a
value. Tab moves between them. The value goes to `ssh` as you type it.
**Values in effect ›** shows what `ssh` will use for the target, with everything
that your ssh config adds, and **All values (N) ›** the complete answer of
`ssh`.

ede reads your ssh config and the files that it includes, and never writes them.
As for `ssh`, it is the one in the home folder of your account, also when `$HOME`
names another folder. `~` on an `Include` line follows `$HOME`.
**[Add ede options for this host]** on the page of a host from your ssh config
makes a target of the same name. The host's own entry stays in effect after it.

**Which value wins.** `ssh` uses the first value that it finds for an option, and
ede puts them in this order:

1. the target in ede,
2. your `~/.ssh/config`,
3. the system's `/etc/ssh/ssh_config`,
4. Global Options, and the general drop time.

`IdentityFile`, `CertificateFile` and `SendEnv` can be given several times, and
their values add up over all four places.

**Drop a silent connection after** takes 5–3,600 seconds and is 45 by default.
ede has `ssh` ask the server for a sign of life three times in that period, so
45 becomes `ServerAliveInterval 15` and `ServerAliveCountMax 3`. `ssh` gives up
when the time for one more question has come, so a dead network can be noticed up
to a third later: with 45, after 45 to 60 seconds. A target can have its own time.
It wins over your ssh config, and the general one does not.

ede sets some options itself, because its connections carry data and are no
terminal: `RemoteCommand`, `RequestTTY`, `EscapeChar`, `ClearAllForwardings`,
`ForwardX11`, `ForwardAgent`, `PermitLocalCommand`, `LogLevel`, `LogVerbose`,
`StdinNull`, `ForkAfterAuthentication`, `ControlMaster`, `ControlPath` and
`ControlPersist`. So no server gets the use of your ssh-agent while ede is open.
Settings refuses them, as it does `LocalForward`, `RemoteForward`,
`DynamicForward`, `Tunnel`, `TunnelDevice`, `LocalCommand` and `SessionType`.
It also refuses `ServerAliveInterval` and `ServerAliveCountMax`, for which there
is the drop time, `Host`, `Match` and `Include`, which are no options, and in a
target `HostName`, `Port` and `User`, which have rows of their own.

**Save** asks `ssh` about the options that you changed, without connecting.
When `ssh` refuses one, nothing is saved, and its message is shown under that
row. When `ssh` is missing or does not answer in 5 seconds, the settings are
saved, and a message says that they were not checked. For this check, and for
**Values in effect**, `ssh` reads your ssh config as it always does, so a
command on a `Match exec` line there runs.

**[Test]** on the page of a target, or of a host from your ssh config, logs in
with the settings as they are on the screen, saved or not, and logs out again. The
first lines of the page say as whom ede logged in and whether the server allows
commands, or why the login failed, with the message of `ssh` that decided it. What `ssh`
has said before that, for example about a key file that others can read, is to be seen when
you run `ssh` for that server in a terminal. Enter or a click on
the lines shows the whole text. **[Stop]**, leaving the page, and changing the
target's settings end a test. Its lines go away with the page.

**Logging in.** ede starts your `ssh`, so the keys, your ssh-agent and your
`known_hosts` work as in a terminal, and ede never sees a key. When `ssh` has a
question, ede shows it in a dialog:

- **New server** shows the fingerprint of a server that `ssh` does not know yet.
  After **Accept and Connect** `ssh` saves the server's key in the file that your
  options name.
- **Password** can remember the password until ede closes, for this target,
  server and question only. A one-time code for which the server asks with the word
  `Password:` looks like one to ede: untick the box for it.
- **Key passphrase** never remembers a passphrase. `ssh-add` with the path of the key, in
  a terminal, gives it to your ssh-agent, and then nothing asks for it.
- **Question** is for one-time codes and everything else. ede never remembers
  the answer. Text that the server wrote starts with your user name and the
  server's name in parentheses.
- Above a question ede shows, indented, what else has arrived: messages of `ssh`, and
  text that the server or a jump host wrote. Do not take such a line for ede's word.
- `ssh` can ask whether to give a key to your ssh-agent, and a security key can ask to be
  touched. ede shows both. What your ssh-agent itself asks does not come through ede. An
  agent that asks in the terminal, such as gpg-agent with pinentry-curses, and ede get in
  each other's way: take one that opens a window.

A question can come up while you type. It takes keys and pasted text only after you have
paused for half a second, so that what you were writing answers nothing, and the status
row says when something was not taken. The mouse and Escape work at once. A question can
also close by itself while you type or paste the answer. The rest of it then goes
nowhere, not into your text and not into the next question, until you have paused for a
second. If you were in another window to copy the answer, a paste within a second after
you are back goes nowhere either. Nor does what you type then, when the next question is
there. For this your terminal has to tell ede that you were away.

**Cancel** and Escape end the login. Only where the question is one of yes or no,
Escape stands for **No**, and `ssh` goes on. Take the time that you need: a login ends by
itself when the server does not answer within 15 seconds (an option `ConnectTimeout`
changes that), or when nothing goes on for two minutes, but never while a question is
open. An answer has at most 1,023 bytes. A
pasted answer loses the line breaks at its end, and is not taken when it has
others, or a tab.

A password is remembered only when the server accepted it. It is not offered to
be remembered for a jump host, where the system does not let ede lock memory, and
where `ssh` cannot recognize the server. That is so when `UserKnownHostsFile` is
`/dev/null` or `none`, and for a server on this computer when
`NoHostAuthenticationForLocalhost` is on. ede does not give a remembered password to a
server whose key `ssh` saved during the same login. It remembers 12 passwords and
forgets the oldest one for the next. **[Forget]** on the target's page deletes the
password, and so does a server that refuses it. When you delete or rename a
target, its password is deleted as you leave Settings.

What **Remember until ede closes** protects: the password is not written to any
file, is not swapped to disk, and is not in a crash dump. But a computer that hibernates
writes all of its memory to disk. On Linux other programs
of the same user cannot read ede's memory after a password was remembered. On
macOS they can. On both systems ede cannot protect it from a program that runs as
the same user and controls the terminal or the keyboard.

**When a server's key changed**, your options decide what `ssh` does:

| Options | What happens |
| --- | --- |
| None of these | `ssh` refuses. A dialog says why and shows the command that removes the old key. |
| `StrictHostKeyChecking=no` | `ssh` logs in with a key or your ssh-agent. **[Test]** shows a warning, and the **Sessions** pane says `(key changed)`. `ssh` turns password login off. |
| `StrictHostKeyChecking=no` and `UserKnownHostsFile=/dev/null` | `ssh` logs in and notices nothing. |

ede runs its commands on the server in `sh`, whatever your login shell there is.
Text that a start-up file such as `.bashrc` prints for programs breaks file
transfer. The page then shows the start of that text.

In `config.toml`:

```toml
[ssh]
drop_silent_after_seconds = 45

[ssh.options]
AddKeysToAgent = "yes"
IdentityFile = ["~/.ssh/id_work", "~/.ssh/id_ed25519"]

[[ssh.targets]]
name = "buildbox"
host = "buildbox.lan"
port = 22
user = "rt"
drop_silent_after_seconds = 20

[ssh.targets.options]
ProxyJump = "bastion"
```

Only a target's `name` is required. It has 1 to 64 letters, digits, dots, `_` and
`-`, does not start with `-` or a dot, and is used once, in upper or lower case.
`port` accepts 1–65,535. An option's value is a string, or a list of strings for
the three options that add up. There can be 256 targets, 64 values in each list
of options, and 1,024 bytes in a value. **Restore Defaults** keeps the targets.
ede 0.4 rejects a file with an `[ssh]` table, or with a shortcut for `save_all`,
`save_copy`, `follow_remote_file`, `disconnect_server` or `reconnect_server`, and runs
with its defaults.

Limits:

- `ssh` on this computer must be OpenSSH 8.5 or newer.
- The path to your ssh config must not contain `*`, `?`, `[`, `"`, `\`, `%` or
  `$`.
- `ssh` reads `/etc/ssh/ssh_config`, and what it includes, as if they were your
  own files: a relative `Include` there is looked up under `~/.ssh`, and others
  must not be able to write to them.
- Global Options are meant for the targets that ede connects to. A jump host
  gets them as well, but where your ssh config uses `CanonicalizeHostname` or
  `Match final` for one of the two and not for the other, they can win over a
  value of your ssh config for the jump host, or lose to one that they should
  win over.
- With two or more jump hosts in a row, ede can say that the last one refused the
  login. When another one did, the page says that ede could not reach the server.
- When ede is killed during a login, Linux ends its `ssh` too. On macOS that `ssh`
  can stay until the server gives up, which is two minutes with the usual settings
  of `sshd`. The `ssh` that leads through a jump host can stay as long on both.
- The list of hosts leaves out names with `*`, `?` or `!`, names that a target
  could not have, and everything after the first 1,000.

#### When a connection drops

A network that is gone for a moment, a server that restarts, a computer that
sleeps: a connection can end at any time. The tabs of its sessions stay as they
are, with their unsaved changes and their undo history. You can go on writing,
and searching in the tabs that have loaded. ede tells it in the status line, tries
to reconnect, and tells that too:

```text
Connection to web1 lost: the server stopped answering. Reconnecting…
Reconnected to web1 after 42 s
```

What needs the server waits meanwhile and goes on when it is back:

- **Save** and **Save As** (`Save of notes.txt waits for web1`). The file gets the
  text that the tab had when you asked for it. When you save the tab again, only
  the newer text is written. When somebody else changed the file meanwhile, you
  get the usual `Save conflict`.
- **Save All** (`Save All waits for web1: 12 files to go`). The tab whose turn it is
  waits as with **Save**. The others get the text that they have when the server is back.
  Escape does not end the waiting.
- a file that is being opened, and the lists of **Open Remote** and **Save As**
  (`Waiting for web1…`). Closing the tab or the dialog cancels that.
- the check whether the file on screen changed on the server. It is done at once
  when the connection is back.
- a followed file (`waiting for web1`). It goes on where it was.

A search over all tabs leaves out those that have not loaded and says so.

You can close a tab, a session or ede while a save waits. ede asks first, and
**[Discard]** gives the save up. **[Save]** leaves it waiting, and the tab stays open.
To quit there is **[Keep Edits]** in place of **[Save]**, because ede does not wait
for the server then (see [Edits kept when you quit](#edits-kept-when-you-quit)). A
new tab that has no file yet keeps its text anyway.

When a save was cut off in its last step, nobody knows at first whether the server
has done it (`Save of notes.txt was cut off. ede checks it when web1 is back.`).
After the reconnect ede looks at the file. It is saved, or ede saves it now, or
somebody else has changed it, which is a `Save conflict`. Escape ends the **Save As** of a
tab from the web, or an export, while it waits. When nobody knows by then what the server
has done, ede says `It is not known whether copy.txt is on web1`, and the tab stays what it
is.

**When ede tries.** ede waits 1, 2, 4, 8 and 16 seconds before the first five
tries, and 30 seconds before each later one. When ten minutes have passed since the
drop it tries at 20, 30, 40, 50 and 60 minutes, and then it stops. It tries at
once, and the times start over, when

- the computer wakes up,
- you switch to a session on that server, or expand a folder in its panel,
- you save a file of it, or type in one (for this at most once in 30 seconds),
- you press **[Reconnect]**.

A connection has to stay for a minute before a new drop starts with short waits
again.

**What is going on** stands behind the name of the session, and in more words in
the **Sessions** pane, next to **[Reconnect]**:

| State | Meaning |
| --- | --- |
| no word | ede is connected. |
| `(not connected)` | You have not reconnected the session since you started ede. |
| `(reconnecting)` | ede tries by itself. |
| `(paused)` | An hour has passed without a connection. |
| `(needs you)` | ede cannot log in alone. |
| `(disconnected)` | You have disconnected. |

With `(not connected)` nothing happens until you press **[Reconnect]**, or open or follow
a file of the server in that session. With `(needs you)` and `(disconnected)` it is **[Reconnect]**,
or picking the server in **Open Remote**. With `(paused)` each of the causes above makes
ede try again.
In a window that is too narrow for the word, only the **Sessions** pane shows it. In a
very narrow one that has the dimmed name and **[Reconnect]** only.

ede asks you nothing while it tries, so no dialog comes between you and your text.
Where `ssh` would ask, or refuses to go on, ede stops trying and says why:
`web1 needs you: the server asks for a password. Use Reconnect.` The same goes for
a key with a passphrase, a server whose key changed or is unknown, a login that is
refused, and a target that is no longer in Settings. **[Reconnect]** then shows the
question or the whole reason. A key in your ssh-agent, a key without a passphrase
and a password that ede remembers bring the connection back without you.

**Menu → Sessions** has **Disconnect from Server** and **Reconnect to Server** for
the server of the session on screen. Both have no shortcut at first (see
[Command IDs](#command-ids-and-default-shortcuts)). **Disconnect from Server** ends
the connection for all sessions on that server in this ede, and ede forgets the
password. The tabs and their text stay.

How soon a silent connection counts as dropped is set by **Drop a silent
connection after**. A shorter time notices a dead network sooner. A longer one
survives longer gaps without a reconnect. After the computer wakes up ede asks the
server at once and waits 10 seconds for an answer. A changed time applies at the
next login to each server.

#### Sessions on a server after a restart

When you start ede again, the sessions on servers are there with all their tabs, and
none of them is connected. Their names are dimmed in the **Sessions** pane, and in
place of a text you see this:

```text
              Not connected to web1.

                  [Reconnect]

  12 Tabs · 2 with kept edits · folder /srv/site
```

ede connects nothing by itself. **[Reconnect]**, on this page or on the session's row
in the **Sessions** pane, connects that one session, and you do this for each session
that you want to use. A second session on the same server needs no second login. Tabs
load when you show them. You can rename, close and sort a session and its tabs without
reconnecting it. New tabs and HTTP(S) tabs of the session wait as well.

#### Edits kept when you quit

When you quit, a file on a server can have unsaved changes while its server is not
connected. ede then asks for each such file:

```text
web1 is not connected, so this file cannot be saved now. Keep Edits
stores your text on this computer until you reconnect the Session.
 >Keep Edits<  [Discard]  [Cancel]
```

When the session has more than one such file, the question has **[Keep All]** too. It keeps
the edits of this file and of all others of the session, without a question for each. When
one cannot be kept, or the server is back meanwhile, ede asks again.

**[Keep Edits]** stores the text, and the file as ede last read it, in ede's profile on
this computer, where only you can read them. The undo history is not kept. The tab
has its `*` after the next start, also while the session is not connected. After a
crash ede has kept the edits [by itself](#unsaved-edits-after-a-crash), and all of the
following applies to them too.

When you have reconnected the session and show the tab, your text is back, as unsaved
changes. Undo leads back to the file as it was. ede compares that with the file on the
server:

| The file on the server | What happens |
| --- | --- |
| has not changed | You go on, and Save works as usual. |
| already has your text | The tab has nothing to save any more. |
| has changed | The status line says so, and Save asks you. |
| is gone, is no longer a file, or cannot be read | The status line says so. Save tells you again, and does not write. |

**When the file has changed meanwhile**, Save writes nothing and shows this:

```text
app.conf changed on web1 while your edits were kept.
On web1 now: 1,204 bytes, changed 2026-12-24 11:02.
Your edits are still in this Tab. Overwrite puts your text over the
file. The change made meanwhile is lost.
 >Keep Editing<  [Open Saved Version]  [Save As]  [Overwrite]
```

**[Open Saved Version]** shows the file on the server in a tab of its own.
**[Overwrite]** puts your text over exactly the version that the dialog names. When
the file changes once more before that, nothing is written and the dialog comes again.
The file keeps the permissions that it has now. When the server is not connected at
that moment, the file is not overwritten later either: save again when it is back.
Only edits to a file on a server that were kept over a restart have this button. Every other `Save conflict`,
on a server and on this computer, has the first three only.

A save of the file that was still waiting for its server is not made after that: the
kept edits take its place.

**How long they are kept.** Until you save the tab, or save it under another name, or
discard the edits. Closing the tab or its session asks before that. When ede ends
before you have saved, the next **[Reconnect]** brings the text back as it was kept
last.

**Without the server.** **Save Copy to This Computer…** writes kept edits to a new
file on this computer, also when the server never comes back. It is in the **File**
menu while the session is not connected, and in the question that comes when you close
the tab. For a new tab without a file, both offer the same.

### Command IDs and default shortcuts

The following rows list stable IDs within each context. An em dash indicates
that a command starts unbound and is available when its surface permits it.

<!-- keymap-defaults:start -->
| Context | Command ID | Defaults |
| --- | --- | --- |
| `global` | `about` | — |
| `global` | `actions` | F2 |
| `global` | `add_tab_to_group` | — |
| `global` | `cancel_search` | — |
| `global` | `close_tab` | Ctrl+W / Cmd+W |
| `global` | `close_tabs_to_left` | — |
| `global` | `close_tabs_to_right` | — |
| `global` | `collapse_tab_group` | — |
| `global` | `disconnect_server` | — |
| `global` | `export_retained` | — |
| `global` | `find` | Ctrl+F / Cmd+F |
| `global` | `find_next` | — |
| `global` | `find_previous` | — |
| `global` | `focus_folder_panel` | Ctrl+T |
| `global` | `folder_options` | — |
| `global` | `follow_file` | — |
| `global` | `follow_remote_file` | — |
| `global` | `go_to` | Ctrl+G |
| `global` | `help` | F1 |
| `global` | `language` | — |
| `global` | `mouse_capture` | — |
| `global` | `new` | Ctrl+N / Cmd+N |
| `global` | `new_folder_directory` | — |
| `global` | `new_folder_file` | — |
| `global` | `next_tab` | F8 |
| `global` | `open` | Ctrl+O / Cmd+O |
| `global` | `open_url` | — |
| `global` | `previous_tab` | F7 |
| `global` | `quit` | Ctrl+Q / Cmd+Q |
| `global` | `reconnect_server` | — |
| `global` | `recovery` | — |
| `global` | `refresh_folder_panel` | — |
| `global` | `refresh_remote` | — |
| `global` | `reload_highlighting` | — |
| `global` | `reload_settings` | — |
| `global` | `remove_tab_from_group` | — |
| `global` | `replace` | Ctrl+H / Shift+Cmd+H |
| `global` | `replace_all` | — |
| `global` | `replace_next` | — |
| `global` | `retry_finish` | — |
| `global` | `retry_highlighting` | — |
| `global` | `retry_refresh` | — |
| `global` | `save` | Ctrl+S / Cmd+S |
| `global` | `save_all` | Shift+F4 / Alt+Cmd+S |
| `global` | `save_as` | Shift+Cmd+S / F4 |
| `global` | `save_copy` | — |
| `global` | `sessions` | — |
| `global` | `settings` | F5 |
| `global` | `suspend` | — |
| `global` | `syntax_theme` | — |
| `global` | `tab_context_menu` | — |
| `global` | `tab_details` | — |
| `global` | `tabs` | — |
| `global` | `toggle_folder_panel` | Ctrl+B |
| `global` | `toggle_follow` | — |
| `global` | `toggle_line_numbers` | — |
| `global` | `toggle_pin_tab` | — |
| `global` | `toggle_poll` | — |
| `editor` | `backspace` | Backspace |
| `editor` | `cancel` | Escape |
| `editor` | `copy` | Ctrl+C / Cmd+C |
| `editor` | `cut` | Ctrl+X / Cmd+X |
| `editor` | `delete` | Delete |
| `editor` | `focus_next` | — |
| `editor` | `focus_previous` | Shift+Tab / Shift+F6 |
| `editor` | `focus_search` | F6 |
| `editor` | `insert_newline` | Enter |
| `editor` | `insert_tab` | Tab |
| `editor` | `internal_paste` | Ctrl+V / Cmd+V |
| `editor` | `move_document_end` | Ctrl+End |
| `editor` | `move_document_start` | Ctrl+Home |
| `editor` | `move_down` | Down |
| `editor` | `move_end` | End |
| `editor` | `move_home` | Home |
| `editor` | `move_left` | Left |
| `editor` | `move_page_down` | PageDown |
| `editor` | `move_page_up` | PageUp |
| `editor` | `move_right` | Right |
| `editor` | `move_up` | Up |
| `editor` | `redo` | Ctrl+Y / Shift+Cmd+Z |
| `editor` | `select_all` | Ctrl+A / Cmd+A |
| `editor` | `select_all_occurrences` | Ctrl+L |
| `editor` | `select_document_end` | Ctrl+Shift+End |
| `editor` | `select_document_start` | Ctrl+Shift+Home |
| `editor` | `select_down` | Shift+Down |
| `editor` | `select_end` | Shift+End |
| `editor` | `select_home` | Shift+Home |
| `editor` | `select_left` | Shift+Left |
| `editor` | `select_next_occurrence` | Ctrl+D |
| `editor` | `select_page_down` | Shift+PageDown |
| `editor` | `select_page_up` | Shift+PageUp |
| `editor` | `select_right` | Shift+Right |
| `editor` | `select_up` | Shift+Up |
| `editor` | `skip_occurrence` | Ctrl+E |
| `editor` | `undo` | Ctrl+Z / Cmd+Z |
| `controls` | `activate` | Enter |
| `controls` | `cancel` | Escape |
| `controls` | `focus_next` | Tab / F6 |
| `controls` | `focus_previous` | Shift+Tab / Shift+F6 |
| `search` | `activate` | Enter |
| `search` | `cancel` | Escape |
| `search` | `close_search` | — |
| `search` | `field_backspace` | Backspace |
| `search` | `focus_editor` | F6 / Shift+F6 |
| `search` | `focus_next` | Tab |
| `search` | `focus_previous` | Shift+Tab |
| `search` | `insert_query_crlf` | — |
| `search` | `insert_query_lf` | — |
| `search` | `insert_query_tab` | — |
| `search` | `move_document_end` | Ctrl+End / Ctrl+Shift+End |
| `search` | `move_document_start` | Ctrl+Home / Ctrl+Shift+Home |
| `search` | `move_down` | Down / Shift+Down |
| `search` | `move_end` | End / Shift+End |
| `search` | `move_home` | Home / Shift+Home |
| `search` | `move_left` | Left / Shift+Left |
| `search` | `move_page_down` | PageDown / Shift+PageDown |
| `search` | `move_page_up` | PageUp / Shift+PageUp |
| `search` | `move_right` | Right / Shift+Right |
| `search` | `move_up` | Up / Shift+Up |
| `search` | `search_details` | — |
| `search` | `toggle_match_case` | — |
| `search` | `toggle_search_scope` | — |
| `search` | `toggle_whole_word` | — |
| `folder` | `activate` | Enter |
| `folder` | `cancel` | Escape |
| `folder` | `delete_folder_entry` | Delete |
| `folder` | `focus_next` | Tab / F6 |
| `folder` | `focus_previous` | Shift+Tab / Shift+F6 |
| `folder` | `folder_context_menu` | Shift+F10 |
| `folder` | `move_document_end` | Ctrl+End / Ctrl+Shift+End |
| `folder` | `move_document_start` | Ctrl+Home / Ctrl+Shift+Home |
| `folder` | `move_down` | Down / Shift+Down |
| `folder` | `move_end` | End / Shift+End |
| `folder` | `move_home` | Home / Shift+Home |
| `folder` | `move_left` | Left / Shift+Left |
| `folder` | `move_page_down` | PageDown / Shift+PageDown |
| `folder` | `move_page_up` | PageUp / Shift+PageUp |
| `folder` | `move_right` | Right / Shift+Right |
| `folder` | `move_up` | Up / Shift+Up |
| `folder` | `narrow_folder_panel` | Alt+Left |
| `folder` | `rename_folder_entry` | Ctrl+R |
| `folder` | `widen_folder_panel` | Alt+Right |
| `picker` | `activate` | Enter |
| `picker` | `cancel` | Escape |
| `picker` | `delete` | Delete |
| `picker` | `field_backspace` | Backspace |
| `picker` | `focus_next` | Tab / F6 |
| `picker` | `focus_previous` | Shift+Tab / Shift+F6 |
| `picker` | `move_document_end` | Ctrl+End / Ctrl+Shift+End |
| `picker` | `move_document_start` | Ctrl+Home / Ctrl+Shift+Home |
| `picker` | `move_down` | Down / Shift+Down |
| `picker` | `move_end` | End / Shift+End |
| `picker` | `move_home` | Home / Shift+Home |
| `picker` | `move_left` | Left / Shift+Left |
| `picker` | `move_page_down` | PageDown / Shift+PageDown |
| `picker` | `move_page_up` | PageUp / Shift+PageUp |
| `picker` | `move_right` | Right / Shift+Right |
| `picker` | `move_up` | Up / Shift+Up |
| `picker` | `picker_next` | — |
| `picker` | `picker_parent` | — |
| `picker` | `picker_previous` | — |
| `picker` | `select_all` | Ctrl+A / Cmd+A |
| `picker` | `select_row` | — |
| `dialog` | `activate` | Enter |
| `dialog` | `cancel` | Escape |
| `dialog` | `close_selected_tab` | — |
| `dialog` | `confirm_replace_all` | — |
| `dialog` | `discard` | — |
| `dialog` | `field_backspace` | Backspace |
| `dialog` | `focus_next` | Tab / F6 |
| `dialog` | `focus_previous` | Shift+Tab / Shift+F6 |
| `dialog` | `move_document_end` | Ctrl+End / Ctrl+Shift+End |
| `dialog` | `move_document_start` | Ctrl+Home / Ctrl+Shift+Home |
| `dialog` | `move_down` | Down / Shift+Down |
| `dialog` | `move_end` | End / Shift+End |
| `dialog` | `move_home` | Home / Shift+Home |
| `dialog` | `move_left` | Left / Shift+Left |
| `dialog` | `move_page_down` | PageDown / Shift+PageDown |
| `dialog` | `move_page_up` | PageUp / Shift+PageUp |
| `dialog` | `move_right` | Right / Shift+Right |
| `dialog` | `move_up` | Up / Shift+Up |
| `dialog` | `recovery_discard` | — |
| `dialog` | `recovery_next` | — |
| `dialog` | `recovery_open` | — |
| `dialog` | `recovery_previous` | — |
| `dialog` | `recovery_retry` | — |
| `dialog` | `retry` | — |
| `dialog` | `retry_refresh` | — |
| `dialog` | `save` | — |
| `dialog` | `save_as` | F4 / Shift+Cmd+S |
| `dialog` | `select_row` | — |
| `dialog` | `tab_context_menu` | Shift+F10 |
| `settings` | `accept_setting` | — |
| `settings` | `activate` | Enter |
| `settings` | `add_shortcut` | — |
| `settings` | `cancel` | Escape |
| `settings` | `cancel_save` | — |
| `settings` | `capture_shortcut` | — |
| `settings` | `discard_capture` | — |
| `settings` | `discard_draft` | — |
| `settings` | `edit_setting` | — |
| `settings` | `field_backspace` | Backspace |
| `settings` | `focus_next` | Tab / F6 |
| `settings` | `focus_previous` | Shift+Tab / Shift+F6 |
| `settings` | `keep_editing` | — |
| `settings` | `move_document_end` | Ctrl+End / Ctrl+Shift+End |
| `settings` | `move_document_start` | Ctrl+Home / Ctrl+Shift+Home |
| `settings` | `move_down` | Down / Shift+Down |
| `settings` | `move_end` | End / Shift+End |
| `settings` | `move_home` | Home / Shift+Home |
| `settings` | `move_left` | Left / Shift+Left |
| `settings` | `move_page_down` | PageDown / Shift+PageDown |
| `settings` | `move_page_up` | PageUp / Shift+PageUp |
| `settings` | `move_right` | Right / Shift+Right |
| `settings` | `move_up` | Up / Shift+Up |
| `settings` | `reload_settings` | — |
| `settings` | `remove_shortcut` | — |
| `settings` | `replace_shortcut` | — |
| `settings` | `restore_defaults` | — |
| `settings` | `save_settings` | — |
| `settings` | `select_row` | — |
| `settings` | `settings_info` | — |
| `settings` | `settings_options` | — |
| `settings` | `use_defaults` | — |
<!-- keymap-defaults:end -->

## Syntax highlighting

Open a supported file to color its editable source. **F2 → Language…** selects
Auto, Plain Text, or a language for the current tab. Languages are listed
alphabetically. **F2 → Syntax Theme…**
chooses a session-wide palette. Tab Details shows the language and highlighting
state. If a file exceeds the size, line, time, or worker memory limit, the whole
revision uses plain text. Use **Retry Highlighting** to retry an analysis failure.
The terminal's `NO_COLOR` setting suppresses colors.

Local overrides live in `$XDG_CONFIG_HOME/ede` when `XDG_CONFIG_HOME` is an
absolute path, or `~/.config/ede` otherwise. Add `highlighting.toml`, then choose
**F2 → Reload Highlighting**. Reload applies the complete configuration once it
validates. Errors appear in Tab Details and the last good configuration stays active.

```toml
default_theme = "Ocean"

[themes.Ocean]
base = "dark"

[themes.Ocean.colors]
keyword = "#68D5F7"
comment = "bright-black"
heading_2 = "bright-cyan"
list_marker = "bright-yellow"
ordered_list_marker = "bright-cyan"
quote_marker = "bright-blue"

[files.names]
".env" = "ini"

[files.extensions]
notes = "markdown"

[fences.aliases]
rs-example = "rust"
```

Theme bases are `dark` and `light`. Colors accept `#RRGGBB` or the ANSI names
`black`, `red`, `green`, `yellow`, `blue`, `magenta`, `cyan`, and `white`, each
with an optional `bright-` prefix. Category names are `comment`, `string`,
`number`, `keyword`, `type`, `property`, `markup`, `function`, `constant`,
`operator`, `punctuation`, `variable`, `tag`, `attribute`, `code`,
`heading_1` through `heading_6`, `list_marker`, `ordered_list_marker`,
`quote_marker`, `code_delimiter`, `fence_language`, `emphasis`,
`strong_emphasis`, `strikethrough`, `link`, `link_target`, `task_checked`,
`task_unchecked`, `table_header`, and `separator`.

Markdown headings have a different color for each level, including headings
underlined with `=` or `-`. Bullets, numbered markers, task boxes, and quote marks
remain distinct in nested lists and quotes. Ordinary prose keeps its terminal
color. Inline backticks and fence delimiters are distinct from code text.
Fences with a recognized language use that language's syntax colors. Markdown
also distinguishes emphasis, strong emphasis, strikethrough, link labels and
targets, table headings and separators, and raw HTML. Reference links and
images use link colors when the current Markdown document defines their label.

reStructuredText (`.rst`, `.rest`) highlights section titles, emphasis,
literals, comments, directives, and references. CSV (`.csv`) and TSV
(`.tsv`) distinguish separators, quoted fields, numbers, and Boolean values.
Separators inside quoted fields use the quoted field's color.

C (`.c`, `.h`), C++ (`.cpp`, `.cc`, `.cxx`, `.c++`, `.hpp`, `.hh`, `.hxx`,
`.h++`), Java (`.java`), and Go (`.go`) highlight comments, strings,
characters, numbers, keywords, types, functions and methods at declarations
and calls, and constants. C, C++, and Go also color fields and operators. C
and C++ color preprocessor directives, and Java colors annotations. Macro
bodies after `#define` keep their terminal color. Headers ending in `.h` open as C; add `h = "cpp"` under
`[files.extensions]` to treat them as C++.

Custom themes can set each category directly. An explicit `markup` override
also supplies heading, emphasis, link, task box, and table heading colors that
have no override of their own. Ordered lists inherit an explicitly configured
`list_marker` when `ordered_list_marker` is absent. Explicit `punctuation`
supplies unspecified list markers, quote markers, code delimiters, and
separators. Explicit `code` supplies an unspecified `fence_language`.

Language IDs are `markdown`, `toml`, `yaml`, `json`, `javascript`, `typescript`,
`python`, `rust`, `ini`, `xml`, `html`, `css`, `rst`, `csv`, `tsv`, `c`,
`cpp`, `java`, and `go`.
Association targets can also be `plain`. Exact basenames take precedence over
custom extensions and bundled extensions. Extensions and fence aliases fold
ASCII case. The fence aliases `text` and `plain` always use neutral code styling.

Place custom Tree-sitter captures in `queries/<language-id>/highlights.scm`.
Use `queries/markdown/inline-highlights.scm` for Markdown inline syntax. For
example, `((primitive_type) @keyword (#eq? @keyword "u32"))` in the Rust query
recolors `u32` using the theme's keyword color. Supported predicates include
`#eq?`, `#not-eq?`, `#match?`, `#not-match?`, their `any-` variants, `#any-of?`,
and `#not-any-of?`. Use the category names above in custom captures. Later
matching custom patterns win. Built-in rules cover the rest of the syntax.

Use the [bundled query registry](src/syntax/engine.rs),
[ede query sources](src/syntax/queries), and grammar versions in
[`Cargo.toml`](Cargo.toml) as starting points. Builds require a C compiler for the
bundled generated grammars. The executable highlights offline.

## Cmd delivery

On a terminal that reports enhanced keyboard support, ede requests disambiguated
key events and accepts Cmd as Super. Detection does not block startup; unanswered
or late capability replies retain portable operation. Acquired keyboard/mouse
modes are restored on exit and suspension.

A terminal can still consume individual Cmd shortcuts. Use the portable
shortcuts in the controls table when Cmd keys are intercepted. A terminal
mapping that sends byte `0x13` for Cmd+S invokes Ctrl+S (Save) in ede. Verify key
mappings in the terminal profile and connection you use, including any tmux or
SSH session.

To try this mapping in iTerm2, add Cmd+S under **Settings → Profiles → Keys →
Key Mappings**, with **Send Hex Code** set to `0x13`. See the
[iTerm2 key mapping documentation](https://iterm2.com/documentation-preferences-profiles-keys.html).

## Storage and architecture

| Module | Responsibility |
| --- | --- |
| `src/bin/ede.rs` / `lib` | CLI, lifecycle boundary, deferred diagnostics |
| `terminal` | Terminal modes, signals, suspend/resume |
| `ingress` / `spool` | Sole stdin reader, bounded VT parsing, streamed paste files |
| `runtime` | Frame scheduling, worker polling, effects |
| `input` / `command` | Text/modifier normalization and shared bindings |
| `app` / `ui` | Modal routing, focus, controls, prepared-frame rendering/hits |
| `picker` | Bounded native directory pages and cancellable background I/O |
| `editor` / `text` | Ordered storage coordination, clipboard/history positions, chunked Unicode layout |
| `document` | Paged text, immutable snapshots, edits, undo/redo, guarded saves |
| `ssh` | Settings for `ssh`, logins and their questions, file transfer (SFTP), commands on a server, reconnecting |
| `recovery` | Owner locks, immutable scratch objects, atomic catalog, bounded persistence worker |
| `status` | Bounded notifications |

`ede::document::Document` is a blocking storage API. Interactive clients use
`StorageService`: bounded submit/poll/cancel operations, a document owner,
separate workers for immutable reads and file preparation, and at most one
independent save worker. Prepared files are installed and saves reconcile on
the owner before acknowledgement. Public snapshot leases block compaction;
internal background readers pin older immutable generations and allow foreground
compaction. Refresh builds a complete private generation and maps its view before
a short guarded owner swap. Terminal restoration precedes worker shutdown waits.
SIGINT/SIGTERM/SIGHUP restore the terminal, store unsaved work once more within two
seconds, and exit `128 + signal`; abnormal termination retains the last complete scratch
checkpoint and the last backup of unsaved edits.

Ratatui/Crossterm provide rendering and mode commands. A dedicated bounded VT
reader avoids Crossterm's whole-string paste allocation. The Unicode segmentation
and width dependencies match Ratatui's resolved versions.

Each running ede keeps its working files in a folder of its own, in `instances/`
in the profile directory: the paged text and undo history of open tabs, a paste
being received, and the list of a search's results. Only your user account can
read them. They are removed on exit and, after a crash, at the next start. After a crash
the ones of files with unsaved edits stay until the edits are saved or discarded. For
that, ede has the disk write the working files every five seconds, and notes in the file
`backup` beside them which part is which text. The next start reads these notes and puts
the edits on their tabs.
`EDE_STATE_DIR` moves them together with the profile. The design uses deliberate
disk storage rather than depending on OS swap.

What ede writes leaves as much free on the disk as it takes, up to 512 MiB. On a disk that
fills up it first refuses large files, and below 8 MiB the next letter. What you have
typed until then can still be saved, and ede can still be closed.

## Development and benchmarks

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo bench --locked --bench storage_bench -- ordinary 1024 copy
EDE_BENCH_MIB=1024 EDE_BENCH_CORPUS=ordinary cargo test --release --locked \
  --test terminal large_file_interactive_benchmark -- --ignored --exact --nocapture
EDE_PASTE_MIB=64 cargo test --release --locked --test terminal \
  large_paste_memory_benchmark -- --ignored --exact --nocapture
EDE_RESOURCE_MIB=256 cargo test --release --locked --lib \
  interactive_resource_and_incorporation_measurements -- --ignored --nocapture
EDE_BENCH_MIB=1024 EDE_PASTE_MIB=64 cargo test --release --locked --test terminal \
  large_recovery_and_refresh_benchmark -- --ignored --exact --nocapture
EDE_BENCH_MIB=1024 cargo test --release --locked --lib \
  document::refresh::tests::large_refresh_storage_measurements -- --ignored --exact --nocapture
EDE_BENCH_MIB=1024 EDE_BENCH_CORPUS=ordinary EDE_BENCH_PEAK_RSS=1 \
  cargo test --release --locked --test terminal \
  large_search_and_replace_benchmark -- --ignored --exact --nocapture
cargo test --locked --test terminal isolated_tmux_editing_and_suspend_smoke \
  -- --ignored --exact --nocapture
EDE_BENCH_CORPUS=ordinary cargo test --release --locked --test terminal \
  sustained_piped_capture_benchmark -- --ignored --exact --nocapture
cargo test --release --locked --test terminal \
  full_session_benchmark -- --ignored --exact --nocapture
```

The opt-in interactive benchmark generates an allocated file, opens it in a real
PTY, measures first displayed text separately from editable Ready, samples
ordinary event-to-visible latency and editor RSS, navigates/edits beginning,
middle and end, and checks saving during edits. Corpus choices are `ordinary`,
`dense`, and `long`; sizes are MiB. Fixtures are isolated and removed afterwards.
Generated files are warm, and a PTY observer does not measure a graphical terminal
or remote transport. Linux CI exercises storage, editing, scratch recovery, and
refresh and search/replacement with 256 MiB and swap disabled. The search benchmark
counts and replaces one marker per MiB, measures input during a dense-match scan,
cancels, verifies the full saved output, and exercises Undo. Set
`EDE_BENCH_MARKER_STRIDE_MIB=8` for an 8 MiB interval between matches when
testing larger files within the existing undo budget.

The full-session benchmark opens 150 tabs, eight of them pinned and a hundred in ten
groups, and measures how soon the screen answers when you switch tabs, type, scroll
the strip, open the Tabs pane, check every tab, and pin or ungroup tabs, and how soon a
second window shows the change. `EDE_BENCH_TABS=2000` opens that many instead; CI runs
both with 256 MiB of memory. `EDE_BENCH_PLAIN_TABS=64` measures a session of 64
tabs without pins or groups instead, and `EDE_BENCH_EDITOR` names another `ede` binary
to run, so that you can compare two versions.

The resource probe runs the coordinator and UI against ordinary, dense, long-line
and mixed Unicode files. It records managed allocation high waters, working-file
sizes/allocated blocks, and reducer/update/render CPU time separately from terminal
transport. These counters do not represent total process memory or physical disk
ownership of shared filesystem-clone blocks.
For the executable benchmarks, `EDE_BENCH_PEAK_RSS=1` also reports the kernel's
lifetime peak RSS using `/usr/bin/time` (`-l` on macOS, `-v` on Linux), separately
from live samples. That tool is needed only for this opt-in measurement.

The storage benchmark also accepts `clone` with a copy fallback and optional
churn edits (up to 1000).
