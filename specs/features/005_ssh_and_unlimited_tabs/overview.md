# SSH and unlimited Tabs

Target release `0.5.0`, set by the user. Project name
`ssh_and_unlimited_tabs`, branch `feat/ssh-and-unlimited-tabs`, based on
`main` at `49f8224` (`0.4.0`). The user gave the requirements on 2026-12-22,
answered a round of questions, and approved the rules below the same day.
On 2026-12-24 the user reviewed mockups of the Open and Open Remote
dialogs, decided the points listed under [Decisions](#decisions), and
approved the staged plan with the instruction to write all twelve stages
out and then build them one after another without waiting for a reading of
these files. Merging into `main` and the release stay with the user, and so
does any change to a rule recorded here as approved.

## Requirements

From the user's message of 2026-12-22.

**The Tab limit**

1. Abolish the limit on the number of Tabs in a Session (`TAB_LIMIT`).
2. Do it by putting unused Tabs to sleep and resuming them, so that the
   number of Tabs is practically unlimited while only a limited number of
   files is held open, and so that the user notices nothing.

**Files and folders over SSH**

3. Open Remote opens a single file on a server over SSH, and a folder.
4. A settings section for SSH, with pages as needed.
5. Targets of the user's ssh config can be used.
6. A password, when that is how the server logs in, is asked for in a
   dialog.
7. ede should not be in the business of storing secrets. ssh-agent and the
   like are preferred; ede should not ask again at every interruption when
   something like ssh-agent can take care of it.
8. Targets can also be added in ede itself: host, port (22 by default) and
   optional ssh options as key and value, among them `UserKnownHostsFile`,
   `StrictHostKeyChecking`, the algorithms and the key to use, plus any
   further valid ssh option the user types.
9. Global ssh options apply to every connection; the same option on a
   target, in ede or in the user's ssh config, overrides the global value.
10. Reliability in the manner of mosh or Eternal Terminal: the connection
    survives interruptions in the background.
11. ede's own features work on server files: pins, groups, line numbers,
    highlighting and the rest.
12. One Session need not mix places: no local file in a server's Session
    and no two servers in one Session. Other Sessions of the same Instance
    may be on other servers or local.
13. Differences between file systems are taken care of where they matter.
14. After ede is closed and reopened, a server's Session is not
    reconnected by itself. The Sessions pane has a Reconnect button; a
    dimmed name shows that a Session is not connected; each Session is
    reconnected on its own. This is not about short interruptions.
15. Copy and paste work between local and server Sessions.
16. Questions to the user are asked in plain words, with context, and
    never mix Tab, Session and Instance.

**Save All**, from the user's messages of 2026-12-25.

17. One command saves everything that is unsaved in the current Session,
    so that nobody saves file by file after a Replace All.

## Out of scope

Not in `0.5.0`: a terminal inside ede; port forwarding; saving with `sudo`;
Windows servers; files of two places in one Session; reconnecting by
itself after ede is reopened; installing anything on a server.

The approved plan had one more point here: "protecting unsaved edits to named
files against a crash of ede (unchanged from `0.4.0`)". The user took it back
on 2026-12-29 (decision 28); it is [stage
11b](11b_unsaved_edits_after_a_crash.md) now.

## Terms

- **Tab.** One open document.
- **Session.** A named set of Tabs. A **local Session** holds files of
  this computer. A **server's Session** is tied to one target.
- **Instance.** One running ede. Several can share a profile.
- **Target.** A server ede can connect to, known by a name: a host of the
  user's ssh config, a target stored by ede, or a server typed in an
  address.
- **Connection.** One login from one Instance to one target, shared by
  that Instance's Sessions on it.
- **Working copy.** The private copy of a document that ede edits.
- **ssh config.** The user's `~/.ssh/config` with its includes, then
  `/etc/ssh/ssh_config`.
- **Asleep.** A Tab whose working copy is on disk and closed. **Not
  loaded.** A Tab whose file has not been read in this run.

## Approved rules

Approved by the user on 2026-12-22, with the decisions and corrections of
2026-12-24 worked in. Each stage file turns its part into exact behaviour.

### Unlimited Tabs

- Tabs sleep by themselves. There is no setting and no mark.
- A Tab that is on screen, loading, saving or receiving live input never
  sleeps.
- Unsaved edits, the undo history, carets, selections and the scroll
  position survive sleeping.
- Working files move from the system's temporary folder to ede's own
  folder (Linux deletes old temporary files after ten days).
- Find and Replace across a Session wake Tabs a few at a time. Replace
  All is no longer refused for lack of free Tabs.
- The Tabs pane gets a box that filters by name.
- The test target is 2,000 Tabs in a Session.
- ede 0.4.x refuses a profile that holds a Session with more than 150
  Tabs or a server's Session.
- ede 0.5.0 does not start while an older ede has the same profile open,
  and says to quit that one first. *(Correction approved on 2026-12-24.)*

### SSH options

- For each option the first of these that sets it wins: the target's own
  options in ede, the user's `~/.ssh/config` (including `Host *`),
  `/etc/ssh/ssh_config`, ede's Global options, ssh's defaults. Options
  that add up, such as `IdentityFile`, add up.
- Settings shows the values in effect for each target.
- A target in ede has a host, a port (22), a user, a key file, a jump
  host, `UserKnownHostsFile`, `StrictHostKeyChecking`, the algorithms, and
  free rows. `ssh` itself checks them before they are saved.
- ede switches off options that would break it (`RemoteCommand` and the
  like), stores its targets in its own settings, and never edits the ssh
  config.
- No switch turns SSH on. ede connects at launch only when it is given a
  server address.
- **Drop a silent connection after**: 45 seconds at first, for all
  targets, and per target. A value in the user's ssh config wins over the
  general one, and Settings shows the value in effect.

### Passwords and questions

- Every question of `ssh` (password, passphrase, one-time code, a new
  server's fingerprint) is an ede dialog. Nothing typed there is written
  to disk.
- **Remember until ede closes**, ticked at first for password logins: one
  small memory area that is kept out of swap and crash dumps; on Linux
  also closed to inspection by other programs (not on macOS). It is
  overwritten on Quit, on Disconnect and when the server refuses it. It
  goes only to the `ssh` that ede started, and only for that server.
  One-time codes are never remembered. It is not encrypted.
- With `UserKnownHostsFile=/dev/null` ede asks every time.

### A changed server key

- By default `ssh` refuses, and ede stops reconnecting and shows why.
- With `StrictHostKeyChecking=no`, a login with a key connects with a
  warning, and a password login fails (the fix is `ssh-keygen -R`).
- With `/dev/null` as well, it connects and nothing can notice.

### Dropped connections

- The working copy is complete and local. Typing, undo and Find carry on.
  Save, opening and the folder tree wait.
- Save writes a new file beside the old one and swaps it in. After a save
  that was cut off, ede compares the server's file before it reports. If
  the file changed meanwhile, the conflict choices of `0.4.0` apply.
- Tries after 1, 2, 4, 8 and 16 seconds, then every 30 seconds for 10
  minutes, then every 10 minutes until one hour after the drop, then a
  pause. It starts again when the computer wakes, when the user switches
  to, types in or saves in that Session, and on Reconnect.
- A refused login stops it at once. So does a changed server key, unless
  the user's options accept it.

### Sessions on a server

- A Session is local or tied to one target. Untitled Tabs and HTTP(S)
  Tabs can sit in, and move to, any Session. Server Tabs move only
  between Sessions on the same target; the move rules of `0.4.0` stay,
  and a group with a server file moves only to a Session on the same
  target.
- Each Instance has its own Connection. Sessions of one Instance on one
  target share a login.
- Names: `site @ web1`, `Session 3 @ web1`. Renaming changes only the
  first part.
- After reopening: dimmed names, a Reconnect button each.
- New, Rename and Delete in the folder panel act on the server.
- Quitting while not connected can keep unsaved edits to server files:
  they are stored on this computer and return after Reconnect, with a
  warning before they overwrite a file that changed on the server.
  Discard and Cancel stay. *(As specified in stage 11: the status line
  warns after Reconnect, and Save then asks with the conflict choices of
  `0.4.0` and a fourth, Overwrite. See decision 25.)*
- The server file on screen is checked for changes by others every 5
  seconds, other server Tabs when they are shown.
- Working copies are readable only by the user and are deleted when the
  Tab closes, when ede quits, and after a crash at the next start, except
  kept edits. *(Since decision 28 those of Tabs with unsaved edits stay
  after a crash, as kept edits, until the user saves or discards them.)*

### Commands and addresses

- **Open** means this computer in every Session. **Open Remote** (the new
  name of Open Remote File) means a server or an HTTP(S) address, files
  and folders. **Follow File** means this computer; **Follow Remote
  File** is beside it in the Streams menu.
- Open Remote is one dialog: a list of SSH servers and an Address field;
  a picked server shows its folders, with a Server row and a Change
  button. In a server's Session it starts on that server. The Session is
  created only when the file or folder opens.
- Addresses: `ssh://[user@]server[:port]/full/path`. No path means the
  home folder. `/~` is answered with an error that asks for the full
  path. A user or port left out comes from the target, the ssh config or
  ssh's defaults. In the dialog's Path field `~/notes.txt` works.
- Where things open:

  | What is opened | From a local Session | From a Session on web1 |
  | --- | --- | --- |
  | A file on this computer | A Tab there | A new local Session |
  | A folder on this computer | A new local Session | A new local Session |
  | A file on web1 | A new Session on web1 | A Tab there |
  | A folder on web1 | A new Session on web1 | A new Session on web1 |
  | Anything on another server | A new Session on it | A new Session on it |
  | An HTTP(S) address | A Tab there | A Tab there |

- HTTP(S) Tabs are always fetched from this computer. Save As in a
  server's Session saves on that server; **Save Copy to This Computer…**
  is under Save As. After reopening they wait for Reconnect like the
  Session's other Tabs.
- Several files at launch must come from one place; HTTP(S) addresses can
  join either. Other mixes are refused with the reason.
- The dialogs say by themselves which part is SSH, and say "HTTP(S)",
  never "web". The switch "Open remote files" is renamed "Open HTTP(S)
  addresses".
- Open, Open Remote and the dialogs that belong to them have one blank
  cell inside their left and right edges.

### Save All

*Added on 2026-12-25 with the user's decision 26.*

- Save All saves every Tab with unsaved changes in the current Session,
  whether typing or Replace made the change. Unchanged files are not
  written, and other Sessions are not touched.
- Quit and closing a Session offer it too, so that there is no question
  for every file.
- Tabs that need a choice stay unsaved and are listed: a Tab without a
  file name, and a file that changed outside ede.
- It works for files on a server, too.

### Unsaved edits after a crash

*Added on 2026-12-29 with the user's decision 28.*

- ede backs up unsaved edits to every file with a name, on this computer
  and on servers, as it does with scratches. After a crash they come back
  as unsaved changes.
- When the file changed meanwhile, ede warns before anything is written
  over it.
- The save that Keep Edits takes the place of at Quit is still not made
  later.

### File systems and the server

- Whether capital letters matter is asked of the server.
- Contents are compared before a file is saved over, because times on a
  server are in whole seconds.
- Files with ACLs, several hard links or special permissions are refused
  as locally, checked with a read-only command first. On a login that
  allows only file transfer the hard link is still refused, because the
  server's listing shows it. *(Correction approved on 2026-12-24.)*
- Names keep their exact bytes.
- Nothing is installed on a server. ede uses SFTP and, for folder search,
  the server's own `grep`. On a login that allows only file transfer ede
  reads the files itself.

## Interaction design

The screens are in the stage files, drawn as text at the size ede draws
them: the Tabs pane filter in [stage 04](04_no_tab_limit.md); the Settings
pages in [stage 05](05_ssh_settings.md); ssh's questions and the
changed-key dialog in [stage 06](06_logging_in.md); Open Remote, Save As
and the menus in [stage 07](07_server_files.md); the Sessions pane with
connection states in [stage 08](08_dropped_connections.md); the folder
panel and the delete dialog in [stage 09](09_server_folders.md); Follow
Remote File in [stage 10](10_server_search_and_follow.md); the page of a
Session that is not connected and the Keep Edits question in [stage
11](11_quit_and_reopen.md); the question with Save All and the list of what
stayed unsaved in [stage 11a](11a_save_all.md). The Open Remote screens follow the mockups the
user accepted on 2026-12-24.

Menu changes: File reads New, Open, Open Remote…, Save, Save As, Save
All, Save Copy to This Computer…, Recovery, Retry refresh, Quit. Streams gains
Follow Remote File… under Follow File…. Sessions gains Disconnect from
Server and Reconnect to Server. Settings gains the section SSH.

## Implementation research

Measured on `0.4.0` with its limits raised, on a 4-core Linux machine:

| Tabs | Open files | First text | Idle processor |
| --- | --- | --- | --- |
| 150 | 607 | 0.4 s | 5% |
| 500 | 2,007 | 1.5 s | 20% |
| 1,000 | 4,007 | 7.5 s | 39% |
| 2,000 | 8,007 | 29 s | 79% |

- Each Tab holds four open files; every Tab is loaded at launch; the file
  monitor looks at every Tab. Hence stages 01 to 04.
- Adding one Tab rewrites the whole catalog: 1.6 ms at 150 Tabs, 28 ms at
  2,000, 570 ms with five Sessions of 2,000. Hence stage 02.
- Reopening a Tab's four files takes about 10 µs; a look at 2,000 files
  takes 3.3 ms.
- OpenSSH 9.6: options on the command line override the user's ssh
  config, so ede hands `ssh` a generated file in the approved order;
  `ssh -G` validates keys and values and prints the values in effect; a
  user's `RemoteCommand` breaks file transfer unless overridden;
  `SSH_ASKPASS_REQUIRE=force` routes every question to a helper, with the
  question as its one argument and no hint of its kind; a changed server
  key asks nothing and ends with `Host key verification failed.`
- One login whose own channel is the file transfer serves further
  commands in 0.01 s each and ends by itself 2 seconds after its parent
  is killed.
- A command sent to `sh` in the form of [stage
  06](06_logging_in.md#commands-on-the-server) returned its output and
  status in 0.01 s; closing its input ended it on the server at once;
  after `kill -9` of the parent with a command in flight the command was
  gone within 0.5 s and both `ssh` processes within 1.5 s; with the
  login gone, a command stopped with status 255 and did not log in
  (`-o BatchMode=yes -o ProxyCommand=false`). Tried with `dash` and
  `bash`.
- `ssh` hands the path of its `-F` file to a jump host's `ssh` without
  quoting, so that path must hold no blank; a jump host that is an ede
  target is found only when its block is in that same file.
- `ssh -E FILE` sends `ssh`'s own messages to the file and nothing else:
  a server's banner and the messages of a jump host's `ssh` stay on
  standard error. Tried in fourteen cases, directly and through
  `ProxyJump`. At `LogLevel=DEBUG1` the line `debug1: Remote protocol
  version` is there exactly when the server was reached. A jump host that
  refuses a login leaves `Connection closed by UNKNOWN port 65535` as the
  outer `ssh`'s last word. After the login, `Connection to HOST closed by
  remote host.` goes to standard error.
- Global `CanonicalizeHostname` and its four companion options act
  between `ssh`'s two readings of its configuration and do nothing under
  `Match final all`.
- A command through a shared connection ends with status 255 for several
  reasons while the connection is fine: a server with `MaxSessions 1`, a
  shell killed on the server, a command that exits with 255.
- Found in review, on OpenSSH 9.6: after about 5,500 keystrokes a
  document of `0.4.0` holds working files that have no name any more
  (compaction); a catalog replaced twice by rename can come back under
  its old inode number; a wrong passphrase prints nothing before the
  question is asked again; the two size answers of a busy log differed
  in 7 of 300 rounds; `ls -ldn` shows no sign of a `user.*` attribute.
- SFTP at 100 ms round trip: open 0.5 s, save 1.2 s, a folder of 5,000
  entries 1.0 s with 8 requests in flight, 18 MiB/s.
- `ServerAliveInterval 2` with `ServerAliveCountMax 3` ended a frozen
  link after 6.0 s.
- A login that allows only file transfer answers every command with exit
  status 1.

## Persistence

| What | Where | Stage | Older ede |
| --- | --- | --- | --- |
| Working files | `<profile>/instances/<instance id>/work/` | 01 | Ignores the folder. |
| The Session catalog while 0.5.0 runs | `catalog`, magic `EDECAT03`: a base and appended changes | 02 | Refuses with `Unsupported recovery catalog; existing data retained`. |
| The Session catalog after the last 0.5.0 Instance quit | `catalog`, magic `EDECAT02`, as 0.4.0 writes it | 02 | Opens it, unless a row below is present. |
| "This Instance is 0.5.0" | `instances/<instance id>/format` | 02 | Not read. 0.5.0 refuses to start beside an Instance without it. |
| A Session with more than 150 Tabs | Ordinary rows | 04 | `Session has too many ordinary tabs`. |
| A Session on a target, and a folder Session on a target | Record kinds `7` and `8` | 07, 09 | `Unknown session record kind`. |
| A Tab with kept edits | Tab kind `5`, two or three files in the recovery store | 11 | Only inside kinds `7` and `8`. |
| The same after a crash, also in a local Session | Tab kind `6`, with an entry of a backup list; the working files stay in `instances/<instance id>/work/` of the Instance that ended | 11b | `Unknown session tab kind`. |
| Which working files have unsaved edits | `instances/<instance id>/backup` | 11b | Not read. While edits of an Instance that ended wait, the catalog stays `EDECAT03`, which it refuses. |
| Targets, Global options, the drop time | `config.toml`, `[ssh]` | 05 | Rejects the file's unknown table: shows `Settings error`, runs on defaults and leaves the file as it is. |
| ede's ssh folder (generated ssh files, sockets) | `instances/<instance id>/s`, or a folder with a short plain path named in `instances/<instance id>/ssh-folder` | 05 | Not read. |
| Passwords, passphrases, codes | Nowhere on disk | 06 | |

## Stages

Each stage is implemented on its `stage/` branch from
`feat/ssh-and-unlimited-tabs`, tests first, and merged into it by a
squashed pull request after its checks pass and a separate review, at the
version in the table, with `Cargo.toml` and the `ede` entry in
`Cargo.lock` in sync. The stage's validation record names `ede --version`.
Stages are built in order. Stages 05 and 06 touch other code than 02 to
04 and could be built beside them. The user can try a build after stages
04, 08 and 12. The feature is finalized as `0.5.0` after the final review
and the user's approval; the user merges into `main`.

| Stage | Stage version | Observable outcome | Validation |
| --- | --- | --- | --- |
| [01 — Working files](01_working_files.md) | `0.5.0-dev.1` | Nothing changes on screen. Working files live in ede's own folder, and what a crash leaves behind is cleared at the next start. | [01 results](01_working_files.md#validation-record) |
| [02 — Saved Tab list](02_saved_tab_list.md) | `0.5.0-dev.2` | Nothing changes on screen. Each change to the Session catalog writes only itself, however many Tabs there are. | [02 results](02_saved_tab_list.md#validation-record) |
| [03 — Sleeping Tabs](03_sleeping_tabs.md) | `0.5.0-dev.3` | Unused Tabs hold no open files and almost no memory. Launch loads only the Tab on screen. Unsaved edits, undo, carets, selections and scroll position survive. | [03 results](03_sleeping_tabs.md#validation-record) |
| [04 — No Tab limit](04_no_tab_limit.md) | `0.5.0-dev.4` | 2,000 Tabs in a Session, a name filter in the Tabs pane, and Find and Replace All across sleeping Tabs. | [04 results](04_no_tab_limit.md#validation-record) |
| [05 — SSH settings](05_ssh_settings.md) | `0.5.0-dev.5` | Settings > SSH lists the ssh config's hosts and ede's targets, Global options and the drop time, shows the values in effect, and lets ssh check every option. | [05 results](05_ssh_settings.md#validation-record) |
| [06 — Logging in](06_logging_in.md) | `0.5.0-dev.6` | A target's Test button logs in. ssh's questions are ede dialogs. A remembered password stays in memory only. A changed server key is handled as the options say. | [06 results](06_logging_in.md#validation-record) |
| [07 — Server files](07_server_files.md) | `0.5.0-dev.7` | Open Remote opens a file on a server in a Session tied to that target; the user edits and saves it over SFTP. Save As names the server; Save Copy to This Computer. | [07 results](07_server_files.md#validation-record) |
| [08 — Dropped connections](08_dropped_connections.md) | `0.5.0-dev.8` | The user keeps typing while ede reconnects on the agreed schedule. Saves wait and finish. A cut-off save is checked before ede reports it. | [08 results](08_dropped_connections.md#validation-record) |
| [09 — Server folders](09_server_folders.md) | `0.5.0-dev.9` | Open Remote opens folders. The folder panel lists the server, with New, Rename and Delete. | [09 results](09_server_folders.md#validation-record) |
| [10 — Folder search on the server, and Follow Remote File](10_server_search_and_follow.md) | `0.5.0-dev.10` | Find across a server's folder uses the server's grep to pick files, or reads them. Follow Remote File follows a growing file. | [10 results](10_server_search_and_follow.md#validation-record) |
| [11 — Quit and reopen](11_quit_and_reopen.md) | `0.5.0-dev.11` | After reopening, server Sessions are dimmed with a Reconnect button each. Unsaved edits can be kept at Quit and return after Reconnect. | [11 results](11_quit_and_reopen.md#validation-record) |
| [11a — Save All](11a_save_all.md) | `0.5.0-dev.11.1` | One command saves every unsaved file of the current Session, and Quit and Close Session offer it. What needs a choice is listed. | [11a results](11a_save_all.md#validation-record) |
| [11b — Unsaved edits after a crash](11b_unsaved_edits_after_a_crash.md) | `0.5.0-dev.11.2` | Unsaved edits to files with a name, here and on servers, are backed up every five seconds and come back after a crash. | [11b results](11b_unsaved_edits_after_a_crash.md#validation-record) |
| [12 — Final checks](12_final_checks.md) | `0.5.0-dev.12`, then `0.5.0` | The whole feature passes live checks in real terminals against Linux and Mac servers, and the README describes it. | [12 results](12_final_checks.md#validation-record) |

### Implementer handoff

Read [AGENTS.md](../../../AGENTS.md), this overview, the assigned stage,
and the validation records and "For later stages" notes of the stages
before it. Start from `feat/ssh-and-unlimited-tabs` after the preceding
stage has merged. Write the focused failing test first. Run the mutation
checks the stage lists and record which assertion failed. Record live
checks as pending until they run. Keep the README current with each
stage's behaviour, without references to these specifications.

When a stage teaches something that changes a later stage, correct the
later stage's file in the same pull request and list the correction under
[Amendments](#amendments). A stage's requirements are not reduced to fit
the implementation. When something can not be built as written, or a
correction would change one of the [approved rules](#approved-rules) or a
decision of the user below, stop work on it and ask the user.

Texts marked **Until stage N** in a stage file are stand-ins that stage N
removes.

## Decisions

### By the user

| # | Date | Decision |
| --- | --- | --- |
| 1 | 2026-12-22 | ede uses only what is on the server (SFTP, and the server's grep for folder search) and installs nothing. |
| 2 | 2026-12-22 | ssh-agent first. For password-only servers ede may keep the password in memory for the life of the Instance, never on disk, done "in the most straightforward, simple and secure manner possible"; not encrypted, but locked, kept out of dumps and wiped. |
| 3 | 2026-12-22 | The retry schedule, including the tries every 10 minutes up to one hour. A changed server key stops retries unless the user's ssh options accept it. |
| 4 | 2026-12-22 | Quitting while not connected can keep unsaved edits for later. |
| 5 | 2026-12-22 | The rules document as a whole. |
| 6 | 2026-12-24 | The time after which a silent connection is dropped is a setting. |
| 7 | 2026-12-24 | Open is always this computer; Open Remote (renamed) is always a server or an HTTP(S) address. ede never connects through the server of the Session the user is in. |
| 8 | 2026-12-24 | Typed addresses hold the full path; `~` is not allowed in them. The user name goes before `@`. |
| 9 | 2026-12-24 | The mockups: the server list with the Address field, the Server row with Change, Save As naming the server, Follow Remote File, Save Copy to This Computer, `~/` in the Path field, a home folder for an address without a path. |
| 10 | 2026-12-24 | HTTP(S) Tabs can sit in any Session, are fetched from this computer, save where their Session is, and wait for Reconnect after reopening. |
| 11 | 2026-12-24 | From a server's Session, a folder on the same server and anything on another server open in a new Session each time. Open in a server's Session opens in a new local Session. |
| 12 | 2026-12-24 | Padding only in Open, Open Remote and the dialogs that belong to them. "HTTP(S)", not "web". |
| 13 | 2026-12-24 | The staged plan, its proposals (the drop-time setting, the 5-second check, private working copies, moves, no switch for SSH, one place per launch, Follow File in a server's Session, the Session names) and its two corrections to the rules. One pull request per stage into the feature branch after checks and a separate review. All stages are written out first; stage 01 follows without a reading by the user. |
| 25 | 2026-12-24 | Kept edits may be put over a file that changed on the server meanwhile. Asked "Allow overwriting a server file that changed while your edits were kept?", the user chose "Add an Overwrite button" at 12:32 Pacific: one step puts the text over the file, and the change made meanwhile is lost. After Reconnect the status line reads `Restored your kept edits to app.conf. The file changed on web1 meanwhile, Save asks before it replaces it.` The dialog at Save has Keep Editing, Open Saved Version, Save As and Overwrite. Save on this computer has no such button and gets none. Specified in [stage 11](11_quit_and_reopen.md#save-after-the-file-changed). |
| 26 | 2026-12-25 | **Save All**, for one Session. The user was asked whether to add a Save All in a later stage and answered "Sure. Will this be for all files everywhere regardless of the change or just the files changed with the Replace?" The answer proposed: every Tab with unsaved changes in the current Session, whether typing or Replace made the change; unchanged files and other Sessions are not touched; Quit and closing a Session offer it too, so that there is no question per file; Tabs that need a choice (no file name yet, or the file changed outside ede) stay unsaved and are listed; server files too. The user: "No lets do the per-Session specific save all like you suggested." Specified in [stage 11a](11a_save_all.md). |
| 28 | 2026-12-29 | **Unsaved edits survive a crash.** The user was told that a crash still loses unsaved edits to files on a server and answered: "hmm that does not seem to align with the resilience & reliability core principle of ede right?" The proposal then: "ede backs up unsaved edits to every named file the same way [as scratches], local and on servers, and brings them back as unsaved changes after a crash. If the file changed meanwhile, it warns you before anything is overwritten." It is built before the final checks, and the save that Keep Edits takes the place of at Quit stays left out. The user: "Ok lets do what you suggest." This changes a point of the approved plan ("Out of scope"). Specified in [stage 11b](11b_unsaved_edits_after_a_crash.md). |

### Made in these specifications

These were chosen while writing the stages. The user has not seen them.
Each can be changed without touching an approved rule; an implementer who
finds one of them wrong amends the stage and lists it under Amendments.

| # | Stage | Choice |
| --- | --- | --- |
| 14 | 01 | Working files are under `<profile>/instances/<instance id>/work/`; a background thread removes the trees a crash left. |
| 15 | 02 | The catalog is a base plus appended changes while 0.5.0 runs (`EDECAT03`) and is written back in the 0.4.0 form when the last Instance quits, so that 0.4.x still opens profiles that hold nothing new. Only an incomplete last change is cut away after a crash; any other fault in the file is damage and is refused with the file untouched. |
| 16 | 03 | At most 12 Tabs are awake in an Instance (the limit `StorageLimits::awake_tabs`). Files named on the command line are checked at launch only for existing and being readable; errors in their content show when the Tab is first shown. Every working file of a document gets and keeps a name, so that a sleeping Tab can always be woken; a document that has one without a name does not sleep. |
| 17 | 04 | The filter's details: it matches the name and group name without regard to case, shows `3 of 2,000 tabs`, is empty when the pane reopens. A path that starts with `-` without `--` is refused with a shorter message now that no count is named. **One bound of `0.4.0` stays: 4,096 Tabs with unsaved changes per running ede.** A Replace All that would go past it changes nothing and says so. *Added when the stage was built:* the Tab allowance is 96 MiB, not 48, so that five Sessions of 2,000 Tabs fit one Instance. A Find reads a sleeping Tab from its closed files and wakes none; only Replace All, a file over 16 MiB, a sleeping Tab whose closed text is not given and the match the user goes to load or wake a Tab, one at a time. The filter matches the name the pane shows, which has no path hint; `[Back]` and a click outside close the pane at once, and only Escape clears the filter first. |
| 18 | 05 | SSH is its own top-level section of Settings with the pages Targets, Global Options and Connection. The drop time S becomes `ServerAliveInterval` S/3 (rounded up) and `ServerAliveCountMax` 3, from 5 to 3,600 seconds. A target's name allows letters, digits, `.`, `_` and `-`; its user those and `@`, `+`. **OpenSSH 8.5 or newer is required.** Restore Defaults keeps the targets. Every ede target is written into every generated file, so that a jump host can be an ede target. Global options are placed for the target ede connects to; for a jump host whose entry makes `ssh` read its configuration twice they can rank differently. A path to the ssh config that holds `*`, `?`, `[`, `"`, a backslash, `%` or `$` can not be given to `ssh`: Values in effect says so. When the ssh folder disappears while ede runs, a new one is made and Connections that lost their socket log in again. The generated files and the sockets live in a folder with a short path without blanks, which for a profile under `Application Support` on a Mac is a private folder under `/tmp`. When `ssh` does not answer the check of options within 5 seconds, Settings saves and says that they were not checked. The 5 seconds are for the whole check, all changed targets together. *Added when the stage was built:* Settings also saves without a check, and says so, when there is no place for the ssh folder and when a path to an ssh config can not be given to `ssh`. Whether `ssh` reads its configuration twice is seen in the first run of the question itself; a second run is made only then, and both share the 5 seconds. `~` and relative paths on an `Include` line follow `HOME`, as in `ssh`; the place of `~/.ssh/config` comes from the account record. An `ssh` that is missing or too old is looked for again each time it is needed. Only a profile whose path has at most 26 bytes has the ssh folder inside; a private folder `s` that is there already is used. A Host has at most 255 characters, a list of options at most 64 values in alphabetical order, and `HostName` is refused among a target's options. An ede target is the same as a host of the ssh config only in the same letters. Restore Defaults asks nothing; the message line says that the targets are kept. After a refused save the page with the refused row opens. The `Control` options are checked against an ssh config in stage 06. *Added after the reviews:* A user without an account record, or with a relative home folder in it, has no user ssh config. The note about options that were not checked names at most three targets and counts the others. |
| 19 | 06 | One `ssh` process per Connection whose own channel is the file transfer. `ssh`'s own messages reach ede on a pipe of their own (`-E`), apart from everything a server, a jump host's `ssh` or a proxy command writes; only they decide how a login ended. While the server has not answered (a jump host that failed), the other text decides one thing: whether ede keeps trying; no host, file or command is ever taken from it. With two or more jump hosts in a row, only the last one's refusal is told from "unreachable". Above a question ede shows the latest lines without saying who wrote them. ssh's questions reach ede through a helper mode of the `ede` program and a socket in a private folder; the helper is answered only when the login's own `ssh` started it. **A key's passphrase is never remembered** (the approved rule names password logins; ssh-agent is the place for keys). A remembered password is given at most once per login attempt, only for the same target, server and question, and not in an attempt in which the server's key was newly accepted. **Only the target's own password can be remembered; a jump host's is asked every time.** A changed key's dialog is built only from the last lines `ssh` itself wrote and names the host that `ssh` names. For a jump host's changed key ede stops and points to Test on the jump host. With `StrictHostKeyChecking=no`, a changed key and a password-only login, ede explains and shows no command. A question whose text the server wrote can only be a password or an "other" question. On Linux the process is marked not dumpable when the first password is remembered. Settings shows what is remembered for a target, with Forget. Test also reports whether the login allows commands. Commands on the server run through `sh` in a form that ends them when ede closes their input or dies, and they can not log in by themselves. The dialogs of ssh's questions have the padding of Open Remote. *Added when the stage was built:* **Cancel in a question ends the login.** It does not answer `no`, because `ssh` would then go on with an empty password; No in a question with Yes and No is an answer, and the login goes on. **A paste into a question stays in memory** and is never written to a working file, as other pastes are; a paste over 1,023 bytes, or one with a control character, is refused whole. `UserKnownHostsFile=none`, and a server on this computer that `ssh` does not check (`NoHostAuthenticationForLocalhost`), count like `/dev/null`: nothing is remembered. A password is remembered only once the server accepted it, and ede remembers at most 12. A dialog of `ssh` opens above everything, also above Settings, and a second question waits for the first; text that does not fit scrolls. A test ends with Stop, when its page is left and when the target's settings change; a save keeps its result, and Enter on the result shows the whole text. Test makes no check of its own before the login; an option that `ssh` refuses is shown under its row. During a login ede ends `ssh` at once, without waiting 2 seconds. Any end of a Connection's first command without its mark means that the login allows no commands. A command's output is kept up to 1 MiB. |
| 20 | 07 | "Same target" means the same name with the same typed user and port. A typed path is taken byte for byte, with nothing decoded. Before every save ede reads the server's file and compares it; this costs a read of the file per save. Saves and renames on servers are kept apart by a lock file of their own, so that a server that stops answering never holds up saves on this computer. ede does not save over files on a server without `posix-rename@openssh.com`. ACLs are looked for with `ls -ldn` (`ls -lden` on a Mac server); on a login that allows only file transfer they can not be seen. **Extended attributes and security labels are not checked on a server, and a save there does not keep them** (a local save refuses such files; over SFTP they can not be seen dependably). When the check for hard links and ACLs gives no usable answer, ede does not save over the file. A file made by Save As on a server has mode 0600, as locally. Folder listings in dialogs stop at 50,000 entries. A Session made from an ede target does not connect after that target was deleted from Settings. *Added when the stage was built:* An HTTP(S) Tab is moved only by the window that has its connection; until its first text is there and while it is being saved, the move is refused with `Tab busy. Retry Move when ready.`; its cached copy goes with it; a group with an HTTP(S) Tab can move. Tabs of piped input and followed files still answer `Cannot move a live stream`. A new Session on a server is made once the file was found, and is taken back when the file does not open. A name with ` @ ` is refused for a server's Session. No preview is shown while a file comes from a server, and a file that is not text is refused at its first piece. At most 3 files are read from one server at a time. `cat x \| ede ssh://…` is allowed; `--follow ssh://…` is refused until stage 10. In Open Remote the hosts of the ssh config arrive after the targets, with the line `Reading ~/.ssh/config…`; Escape while connecting only ends the login; a long reason of a failure is shown whole, in up to 3 rows above the list; a small window drops the Server row, puts `[Change]` with the buttons, and has no padding at 40 columns; Tab goes from the list to Path before `[Change]`; `Showing N entries.` gives the real number; a path with `..` is kept as typed; a file opens by its typed path when the folders above it can not be listed. Open and the two steps of Open Remote have the padding; Save As, Save Copy to This Computer, Follow File and Export Retained Copy keep the edges of 0.4.0 (the user was told of this scope on 2026-12-24). The background of an error goes from edge to edge and covers only the rows that its text needs. `ls` on a Mac server is called with `-q` as well. On a login that allows only file transfer the listing is read until the file's line is found, and only a file beyond the first 50,000 entries is not saved over. **BusyBox `ls` shows no sign of an ACL, so a save on such a server drops one.** All servers of a profile share one lock file: a server that stops answering during the swap can hold up the last steps of saves to other servers, in other Instances with the same profile, for at most 60 seconds, or 10 minutes while its disk finishes a write (stage 12), never a save on this computer. This is known and left: a lock for each server would need to know when two names lead to the same computer. A save on a server reserves its path in the catalog like a local one; paths are told apart by the server of the Session. Two needs of one server at the same time share one login. A Connection stays as long as the profile has a Session on that server, also one that another Instance shows. A second thread checks the server file on screen, so that a slow server holds up no check of a local file. A refresh that finds the same text says `The file on web1 has the same text`. Errors of an open have the words of a local open. `Save Copy to This Computer…` has the command id `save_copy` and is disabled in a local Session's menu. Follow File in a server's Session opens the follower in a new local Session, with the first line `On this computer. The file is followed in a new local Session.` (stage 10 had this); Export Retained Copy writes to this computer (since stage 10: that of a file followed on a server writes to the server). Save As of an HTTP(S) Tab in a server's Session says `Saved NAME to web1`. ` (key changed)` follows the Session's name in the Sessions pane. *Added after the reviews:* A save is refused also when the file's folder gives new files an ACL, or when the server lets others use the new file although the old one was private. A Connection ends when its oldest request has no answer for 60 seconds, whatever else the server sends; the last steps of a save have 10 minutes together. An ede target that is gone shares no login with a host of the same name. The address in Open Remote stays on screen until its file is found, and another choice ends the login. Files named at launch do not take the focus from another Session or from unsaved changes. |
| 21 | 08 | The state words `(reconnecting)`, `(paused)`, `(needs you)`, `(disconnected)` after the Session's name, and the Reconnect button in the Sessions pane. No dialog ever opens by itself during a drop; the user chooses Reconnect to answer a question. Restarts of the schedule are at least 5 seconds apart, and typing causes one at most once in 30 seconds. After a restart the schedule's times count from the restart. A login that drops again within 60 seconds does not reset the schedule. An answer ede can not read stops the tries. Menu commands Disconnect from Server and Reconnect to Server. A wake is noticed by a jump of the clock. A changed drop time applies at the next login. While building: the state word stands on the button of the first row and in the Sessions pane, not in messages and questions, and every row that is not connected has the Reconnect button. A server that ede has never reached is not tried again by itself. A waiting save writes the text of the moment of Save. Opening a dialog on the files of a server also starts a try, and picking the server in Open Remote is a Reconnect. A search over the Session skips Tabs whose text is still on a server that is away. |
| 22 | 09 | New, Rename and Delete on a server are refused while not connected and never run later. A delete or rename cut off by a drop is never retried; ede reports what the server shows. A delete removes only what was counted for the confirmation, and before it removes anything in a folder it checks that the folder's real path still lies under the entry the user confirmed. Folders on screen are checked every 5 seconds. The server follows link chains (no three-link limit). *Added when the stage was built:* the folder is checked before each round of up to 32 removals, not once for each folder and not before each entry. A delete on a server has no limit on the number of entries. A save to a server waits while this ede renames something there, and a rename waits for no save. After a rename whose answer was lost, Tabs move only when the server shows the new name; a new file whose answer was lost is reported and not opened. Quit waits for a rename that was sent and for a delete. What holds the opened folder can not be deleted, also through a link. At most 50,000 entries of a folder are read and 5,000 shown. A message about what became of a change on a server is not covered by news of the connection. Save As starts in the server's folder only for the Tabs of that Session. |
| 23 | 10 | The server's `find` and `grep` only name candidate files; ede reads those and decides every match itself, so results equal a local search (hidden names and `.git` are judged by the names on the way, as locally), except that the server follows longer chains of links. With Match case off and a query outside ASCII, ede reads all files. Follow asks once a second over SFTP; when the answers differ it opens the path anew and compares the last 4 KiB, and only a mismatch means a replaced file. *Added when the stage was built:* chains of links are followed to any length on a server also where ede reads the files itself. The `find` of the server follows no links, because it would walk a folder once for each way that leads there; it names the links, and ede asks it to walk where they lead and works out the order and the paths of a local search. A file with two names (hard links) is found under both. When a program of the server is ended or fails, the Summary says that files may be missing, and Replace All asks for a new search. A follower compares the 4 KiB again whenever the file changed; after a rotation it stays with the old file until that stands still for a second, five at most. Export Retained Copy of a followed file on a server writes to that server, not to this computer (decision 20 said otherwise), and never to the path of the followed file. |
| 24 | 11 | Kept edits are complete files in the recovery store (the file as last read, the text, and the text of a save that was cut off), without the undo history. They stay until the Tab is saved by a window that restored them, or discarded, so a crash after they came back does not lose them. **The details of Overwrite (decision 25):** Keep Editing has the focus and Overwrite has no key of its own; it replaces only the version its dialog named, through every step of a server save; a file that changed again asks again, with Overwrite for the newer version; a file that is gone or can not be read gets no Overwrite, and Save As writes it; an Overwrite cut by a drop is never made later by itself; no other conflict, on a server or on this computer, gets the button. Everything in a Session that is not connected waits, untitled Tabs included; Save Copy to This Computer still works there for kept edits and untitled Tabs, so that text on this computer never depends on a server. Keeping is offered only at Quit. *Added when the stage was built:* a Session is connected in a window when the user has reconnected it there, made it there, or opened a file of its server in it. Keep Edits is refused when another window has kept edits to the same file already; edits that can not be read are replaced by newer ones. A missing stored file does not refuse the profile. The space bar presses Overwrite, but no other button of that dialog. **Not handled:** when another window keeps edits to a file, a Tab of it that is closed here within the next quarter of a second goes without the question about them. |
| 27 | 11a | How decision 26 is built. **At Quit the button saves the files of one Session**, that of the file in question, so that a window with several Sessions asks once for each; all questions of a Quit offer it when one of its Sessions has more than one file to ask about, and every button keeps its place; it never saves a file whose edits were discarded or kept earlier in the same quit, and stops the quit when something could not be saved. **Keep All** is its counterpart for a server that is not connected. Save All goes through the Tabs one after the other and never has more of them awake; each file gets the text of its turn; Escape stops it. It waits for a server that is away, as Save does. The result is a line in the status row, and a dialog only when a save met a conflict or failed; Tabs that merely have no file name are named in the row. That dialog takes no keys for half a second, because it can come up while the user types. The shortcuts are Shift+F4 and Alt+Cmd+S (Ctrl+Alt+S can arrive as Escape and Ctrl+S in `tmux`). In a Quit in which some file can be saved, every question begins with the focus on Cancel, also those with Keep Edits, so that the same keys do the same for each file (stage 11 has the focus on Keep Edits, which stays so when no file can be saved). Closing several Tabs at once still asks per file, and there is no Discard All. The stage's number and version stand between those of stages 11 and 12, which stay as they were. |
| 29 | 11b | How decision 28 is built. **No copies:** the working files already have every edit; every five seconds (the setting of the scratches) ede waits until the disk has them and notes in a small file where the texts are, so that the cost does not depend on the size of a file. After a crash these files become kept edits of the Tab as in stage 11, now also for files on this computer, and everything about kept edits applies: they stay until saved or discarded, one Undo gives the file, Overwrite only on a server. **A closed terminal window counts as a crash** and loses nothing. **Another window that is open takes the edits over** within seconds, otherwise the next start does. A second text for the same file, from another window, goes in a Session `Recovered edits`. **The same command again** (`ede a.txt`) shows the Session with the edits after a crash and not a new one, unless another program has changed the file. Only a decision of the user ends a backup, and a discard is on the disk before the Tab goes; discards at Quit and Close Session count when all questions are answered. The undo history does not survive a crash. There is no switch to turn it off. |

### Open

Nothing is open.

## Amendments

| Stage that taught it | File | Amendment |
| --- | --- | --- |
| 01 | [01](01_working_files.md#implementation-notes-and-amendments) | The stage's own text was corrected after the build: the desktop clipboard has no early thread; an early paste is staged and then refused as in 0.4.0; `Startup::Legacy` uses its store's folder; the sweep removes a dead Instance's whole folder in the background; checks C1, C4 and C7 to C10 say how they are made. Opening a 200 MiB file is 1.56 times slower than 0.4.0 with a memory-backed temporary folder and equal to 0.4.0 with that folder on disk; the 8 MiB sync that causes it stays. |
| 01 | [02](02_saved_tab_list.md#older-versions) | The sweep removes a dead Instance's whole folder since stage 01. Stage 02 only adds `format` to what `remove_instance` removes. |
| 01 | [12](12_final_checks.md) | The speed bound for a local 200 MiB file is against 0.4.0 with its temporary folder on the same disk as the profile. |
| 02 | [02](02_saved_tab_list.md#implementation-notes-and-amendments) | The stage's own text was corrected after the build: converting the catalog at a start checks no reserve and can fail without stopping the start, as 0.4.0 starts on a full disk; what was read is confirmed (a sync, or a compaction once a sync has failed) before anything is done with it, also after a full load; a block whose cut can not be synced is written back; the check for an older ede runs before the Instance's folder is made; the journal has fault points of its own for tests; the rules of the catalog are in `records.rs`; the Image costs about 760 bytes per Tab, not 250; checks C1 to C4, C7 to C9 and C13 say how they are made. After the separate review: what is read is synced at once; after a failed sync the file is read again, and what it has counts; a change whose receipt the file has lost was not made and is reported (`The disk did not keep the change`); no change writes journal mode beside an older ede that started while the catalog was still at rest. |
| 02 | [01](01_working_files.md#for-later-stages) | The refusal beside an older ede comes before the Instance's folder exists, so it has no `remove_work` to call. |
| 02 | [04](04_no_tab_limit.md) | The catalog's memory is about 760 bytes per Tab. The limit's check is in `catalog/records.rs`. C8 adds 0.4.0's check of the count to the frozen 0.4.0 code. C15 repeats stage 02's C7 with five Sessions of 2,000 Tabs, which stage 02 could not build. |
| 02 | [07](07_server_files.md#acceptance-and-checks), [09](09_server_folders.md#acceptance-and-checks) | C17 and C13 need a frozen copy of 0.4.0's record decoder: stage 02's frozen 0.4.0 code decodes with the current `codec.rs`. |
| 02 | [12](12_final_checks.md#performance) | The bound for adding a Tab to the catalog is at most 1 ms at 5 × 2,000 Tabs, not "no growth beyond 2 times": stage 02 measured 2.8 times between 150 and 10,000 Tabs, all under a millisecond, and what grows is a look through records in memory. |
| 02 | [02](02_saved_tab_list.md#regression) | The macOS and memory-capped benchmark runs of pull request 74 are recorded. |
| 03 | [03](03_sleeping_tabs.md#implementation-notes-and-amendments) | The stage's own text was corrected after the build: every working file has a fixed name, and the sleeping record lists no paths and no limits; a sleep releases 32 KiB and 4 KiB; a file without a name is found by comparing device and inode; the three states are one type with one function that brings a Tab back; `view` holds only the extra carets, whole-word mode, the preferred columns and the carets of the undo steps, so a lost `view` costs only those; dialogs and queued input keep no Tab awake; the Tab on screen counts as used last; a scratch also waits for the acknowledgement of its checkpoint; a sleeping scratch never goes back to not loaded; showing a Tab waits 100 ms for its file; a canceled load returns a Tab to not loaded; the Tab on screen is tried again every second; room is made by putting Tabs to sleep in an open and a load too; files named on the command line are checked before the first is shown; a search across the Session and Replace All load or wake each Tab once; a resting Tab is charged 5 KiB plus six times its path, not 1 KiB plus four times, and a rename changes its charge; closing a scratch that another Instance changed does not wake it; the idle work that every Tab costs is described; the first text with 150 files may take twice as long as with one, not 1.5 times; checks C1, C2, C4, C5, C8, C10, C12, C14 and C16 say how they are made. After the separate review: an action on a Tab that is on screen and still asleep wakes it first; a Tab that the storage owner refuses to put to sleep is left alone for 5 s, and at most 8 Tabs go to sleep in one turn; a move takes no text from a resting scratch; a rename by another Instance changes a resting Tab's charge too; only the extra carets in `view` are checked against the length of the text. |
| 03 | this file, decision 16 | The number of awake Tabs is the limit `StorageLimits::awake_tabs`, not a constant `AWAKE_TABS`. |
| 03 | [04](04_no_tab_limit.md#the-limit-goes) | Close to 9,000 resting Tabs fit the Tab allowance with paths of 80 bytes, not about 35,000. Five Sessions of 2,000 Tabs in one Instance do not fit; how stage 04 deals with that is open there. |
| 03 | [04](04_no_tab_limit.md#launch-with-many-files) | Files named at launch enter the saved Tab list in one catalog change or a few, not in one each (a decision made in the specification). The work that still visits every Tab in an idle Instance is listed. 96 MiB is recommended for the Tab allowance; the choice stays open there. |
| 03 | [04](04_no_tab_limit.md#find-and-replace-across-a-session) | What stage 03 leaves of a search across the Session is stated. A replaced text's files are found by their fixed names, not by paths in a record. The result list holds no snapshot between drawings (a decision made in the specification). |
| 04 | [04](04_no_tab_limit.md#implementation-notes-and-amendments) | The stage's own text was corrected after the build: the Tab allowance is 96 MiB, which closes what the stage had left open; the files of a launch enter the list in one catalog change; the strip's slots are wider from 1,001 Tabs, not 1,000; the filter matches no path hint, its picture is the one a test draws, the row keeps room for the longest count and drops the count, the label and the full button labels in that order, a heading's check and Close Tabs to Left and Right cover the whole section, no match has no buttons, and `[Back]` and a click outside close at once; a Find reads a sleeping Tab from its closed files without waking it; a search loads or wakes one Tab at a time, with up to 4 more than the 12 awake; the rows of a resting Tab are read again when drawn and the list keeps no text; Replace All looks first and then changes one Tab at a time, opens its files as Tabs in one change, and counts only Tabs without unsaved changes in its refusal; a Tab that cannot be read, woken or loaded is skipped with the reason; checks C4, C12 and C13 and the benchmark say how they are made. After the review: Replace All names a resting Tab whose file changed since the search; Close Tabs to the Left and to the Right are not offered while the filter has text; a search that waits for room has the changed scratches stored at once; a sleeping Tab whose closed text is not given is woken, or skipped with the reason. The user has not seen these. The review's result is in the stage's validation record; a second look at the corrections is pending. |
| 04 | this file, decision 17 | The choices made while building stage 04 are added to the decision. |
| 04 | this file, approved rules | Not changed, and for the user to decide: "Find and Replace across a Session wake Tabs a few at a time" reads differently from what is built. A Find wakes none, and Replace All wakes or loads one at a time. |
| 05 | [05](05_ssh_settings.md#implementation-notes-and-amendments) | The stage's own text was corrected after the build: whether `ssh` reads its configuration twice is seen in the first run of the question, and a second run is made only then, both within one limit of 5 seconds; `~` and relative paths on an `Include` line follow `HOME`; a path that can not be included and a missing place for the ssh folder do not refuse SSH but show in Values in effect, and a save then goes through with `SSH options were not checked`; an `ssh` that is missing or too old is looked for again; only profiles with a path of at most 26 bytes have the ssh folder inside, an existing private `s` is used there, and the note `ssh-folder` is written after the folder; a Host has at most 255 characters, options are in alphabetical order, a list has at most 64 values, `HostName` in a target is refused with `Use the Host row of the target.`, and a key with a row of its own that is typed under More options is taken and the message line says where it went; names are compared with the ssh config's in their exact letters; reading the hosts stops at 1,000 files and at a file that includes itself; Restore Defaults has no confirmation, and the message line says that the targets are kept; a refusal can name another target than the one asked about, and the page of the refused row opens; a save can be cancelled while `ssh` is asked; the title shows `User config`, the pictures are those of the program, the sidebar needs 64 by 10, buttons go below a field under 70 columns, Values in effect shows yes and no; ede 0.4.0 shows `Settings error` for a file with `[ssh]`; checks C4, C9 and C10 say how they are made, and thirteen mutations were added. The user has not seen these. |
| 05 | [05](05_ssh_settings.md#after-the-reviews) | Two separate reviews and Codex's review were made, and the code and the stage's text were corrected: the check before a save has one limit of 5 seconds for all changed targets together, and its note names at most three of them; a user without an account record, or with a relative home folder in it, has no user ssh config; the reason under a field moves the rows below it, for clicks too; a click that is being made while hosts, the line about `ssh` or values arrive is dropped only when the rows, the name of a host or a text of more than one line changed; after Reload, Discard or Save the cursor stays on its target or option; Home and End reach the ends of a long list; the unit tests are in the files of their code; the README names the other refused keys, `Match exec` and where the ssh config is found. Left as it is: a target added in the draft that deletes the last one takes that one's table in `config.toml`, with its comments. The user has not seen these. |
| 05 | this file, decision 18 | The choices made while building stage 05 are added to the decision. A path that can not be included "is refused" now reads that Values in effect says so. |
| 05 | [06](06_logging_in.md#acceptance-and-checks) | `ControlMaster auto` in the ssh config is checked in stage 06's repeat of C4. Stage 05 gives `ssh` no `Control` argument and has no socket. |
| 05 | this file, approved rules | Not changed, and for the user to see: "`ssh` itself checks them before they are saved." Settings saves without a check, and says so, when there is no usable `ssh`, when `ssh` does not answer in 5 seconds (both in decision 18 from the start), and now also when there is no place for the ssh folder or a path to an ssh config can not be given to `ssh`. |
| 06 | [06](06_logging_in.md#implementation-notes-and-amendments) | The stage's own text was corrected after the build: a paste into a question is kept in memory by the input thread and never written to a working file, and ede reads the terminal itself; Cancel ends `ssh` and answers nothing, because a refused question makes `ssh` try an empty password; No in a question with Yes and No is an answer; a question that starts with `(` is never one of `ssh`'s own; during a login `ssh` is ended with `SIGTERM` at once, and the signals go to its process group; any end of the first command without the mark means that commands are not allowed; `debug2:` and `debug3:` lines are set aside; the results Needs you, Options refused and Unavailable have their texts, and so have the limit of 120 seconds and a failure through a proxy command; the changed-key dialog says what to do when it has no command, and the page keeps a red line; `UserKnownHostsFile=none` and `NoHostAuthenticationForLocalhost` count like `/dev/null`; the memory area has 16 places, 12 of them for remembered answers; Test makes no check of stage 05 first, ends with its page or a change of the settings, and shows its result in a row that opens the whole text; the dialogs scroll, have a first focus that changes nothing, and are a layer of their own; `nix` gained only `mman`; the quoting function is in `src/ssh/command.rs`; checks C5 to C9, C12, C14, C15 and C17 and the regression say how they are made, and twelve mutations were added. The user has not seen these. |
| 06 | this file, decision 19 | The choices made while building stage 06 are added to the decision. |
| 06 | [06](06_logging_in.md#after-the-reviews) | Four separate reviews were made, and the code and the stage's text were corrected: a server can write lines among `ssh`'s own, so lines from before the key check are dropped, the Changed key dialog shows only a name, a file and a command that ede knew or made itself, a list from a server is shown only when it is a list of names, nothing is shown above a new server's fingerprint, and after the login no line of `ssh` is shown; another exit status than 255 gives `ssh stopped without a message`; a server's `Received disconnect from` line counts in place of `Disconnected from`; on Linux an `ssh` that has not logged in ends with a killed ede, on macOS it stays until the server gives up; only notes, questions and answers are progress for the limit of 120 seconds; a window that is too small and a key that is held answer nothing; the password of a target that was renamed or deleted is wiped when Settings is closed. Stages [08](08_dropped_connections.md#the-schedule), [11](11_quit_and_reopen.md#quit-and-kill-in-every-state) and [12](12_final_checks.md#security-review) say what follows for them. Decision 19 is not changed. The user has not seen these. |
| 06 | [07](07_server_files.md#files-ede-does-not-replace) | The quoting function is `quoted` in `src/ssh/command.rs` since stage 06. Whether a login allows commands is asked with `are_allowed`, which gives no answer when the Connection ended. |
| 06 | [08](08_dropped_connections.md#the-schedule) | A try does not refuse a question: ede ends `ssh`. The result "needs you" of stage 06 does not carry the kind of question; stage 08 adds it. A drop is the Connection's last event, `Dropped` with the reason. |
| 06 | [10](10_server_search_and_follow.md#how-the-files-are-picked) | The quoting function is that of stage 06. A command of stage 06 keeps 1 MiB of output and hands it over at its end; stage 10 takes the output of its command while it runs, up to 8 MiB. |
| 06 | [12](12_final_checks.md#live-scenarios) | L9 tries the system clipboard on a Linux desktop after a password was remembered, and a password that is typed and pasted. Stage 06's C14 could not try the X11 clipboard of the whole program. |
| 06 | this file, approved rules | Not changed, and for the user to see: "With `UserKnownHostsFile=/dev/null` ede asks every time." ede also asks every time with `UserKnownHostsFile=none` and for a server on this computer that `ssh` does not check (`NoHostAuthenticationForLocalhost`). "Nothing typed there is written to disk": typed characters passed through ede's queue of input events, which is ordinary memory and is not overwritten. Since stage 12 they wait in the locked area there, too. |
| 07 | [07](07_server_files.md#implementation-notes-and-amendments) | The stage's own text was corrected after the build: a new Session on a server is made once the file was found and is taken back when the file does not open; ` @ ` in the name of a server's Session is refused; no preview is shown while a file comes, a file that is not text is refused at its first piece, and three files come from one server at a time; errors of an open have the words of a local open; `cat x \| ede ssh://…` is allowed and `--follow ssh://…` is refused until stage 10; the hosts of the ssh config arrive after the targets, with `Reading ~/.ssh/config…`; Escape while connecting only ends the login; long reasons are shown whole, in step 1, in step 2 and in a Tab that is not connected; a small window drops the Server row, moves `[Change]` to the buttons and has no padding at 40 columns; Open has the padding too, and the background of an error goes from edge to edge over the rows of its text; Tab goes from the list to Path before `[Change]`, and a press on Cancel or `[Change]` that is held while a list arrives still works; `Showing N entries.` gives the real number, listings are kept while the dialog is open, a path with `..` is kept as typed, and a file opens by its typed path when the folders above it can not be listed; `ls` on a Mac server gets `-q` as well, the listing of a file-transfer-only login stops at the file's line, and BusyBox `ls` shows no ACL; a link count of 0 and an unknown character after the permissions are no usable answer; step 9 also compares owner and group; one lock file serves all servers of a profile, which is known and left with its reason; a save on a server reserves its path in the catalog, told apart by the server; Save Copy to This Computer has the id `save_copy` and is disabled in a local Session; a second monitor thread looks after the server file on screen, with `REALPATH` and `LSTAT`; a refresh that finds the same text says so; two needs of one server share one login, and a Connection stays as long as the profile has a Session on the server; 0.4.0 refused the move of an HTTP(S) Tab and stage 07 allows it, from the window that has the connection and not while the Tab is busy; Follow File in a server's Session opens in a new local Session; Save As of an HTTP(S) Tab in a server's Session names the server; checks C6, C8, C9, C11 and C12 say how they are made, and two mutations were added. The user has not seen these. |
| 07 | [07](07_server_files.md#after-the-reviews), [08](08_dropped_connections.md#when-a-connection-counts-as-dropped) | What the reviews of stage 07 changed is listed in its section "After the reviews". Stage 08 has the new wording of the 60 seconds, and one more reason for a drop: a save that was given up at its last step. |
| 07 | this file, decision 20 | The choices made while building stage 07, and after its reviews, are added to the decision. |
| 07 | [10](10_server_search_and_follow.md#acceptance-and-checks) | Follow File in a server's Session opens the follower in a new local Session, with its first line, since stage 07. Stage 10's text says so, and its check C14 stays. Until stage 10 is built, `--follow ssh://…` is refused at launch with `following a file on a server comes in a later version`. |
| 07 | this file, approved rules | Not changed, and for the user to see: "Files with ACLs, several hard links or special permissions are refused as locally": an ACL is not seen on a server whose `ls` is that of BusyBox and that has no `getfacl`, and a save there drops it. |
| 08 | [08](08_dropped_connections.md#implementation-notes-and-amendments) | The stage's own text was corrected after the build: a wake is noticed where the schedule is driven, not on the thread of each Connection; anything that arrives after a wake is a sign of life; a connection that is cut after 2 seconds each time is tried at 1, 5, 11, 21 and 39 seconds, not 5 times in 31; `no answer for 45 s` is no text of its own; two more reasons of Needs you; the dialogs of Open Remote and Save As wait, not the open or save behind them; closing a Session whose saves wait asks instead of refusing; an uncertain save on a server shows no dialog. The fixture server freezes and cuts by itself, so there is no test proxy. |
| 08 | this file, decision 21 | The choices made while building stage 08 are added to the decision. |
| 08 | [09](09_server_folders.md#acceptance-and-checks), [11](11_quit_and_reopen.md#acceptance-and-checks) | Where their checks speak of "the proxy", the fixture server of stage 08 (`freeze`, `go`, `come_back`) does the same. Only C14 of stage 09, which adds 100 ms to each direction, needs something between `ssh` and the server. |
| 09 | [09](09_server_folders.md#implementation-notes-and-amendments) | The stage's own text was corrected after the build: a changed folder is noticed by a time in whole seconds, so one that changed within the last day is listed once more; a folder is read up to 50,000 entries; `Not connected to web1` with `[Retry]` stands in the panel when nothing was listed yet; New, Rename and Delete run beside the window; what the status says while the result of a change is not known; the checks of a delete are made in rounds; the number after a cut reads `at least` when an answer was lost; what became of a change stays in the status line; Find no longer hands a server's folder to the search of this computer. |
| 09 | this file, decision 22 | The choices made while building stage 09 are added to the decision. |
| 09 | [09](09_server_folders.md#after-the-reviews) | Six separate reviews were made, and the code and the stage's text were corrected: a Tab follows a rename also through a link; a rename that ede hears of only after a reconnect is never taken back; a save looks at the real path before it goes into a folder that is being deleted; a delete can be given up while it waits for the server; the list of what is deleted has at most 1 GiB; ede asks about a lost answer until it has one, and says so when it can not know; a new file opens only when the user is still at its name; once a name is sent, leaving the field only closes it; when the name field goes away the panel has the keyboard, not the document, for a folder of this computer too. Decision 22 is not changed. The user has not seen these. |
| 10 | [10](10_server_search_and_follow.md#implementation-notes-and-amendments) | The stage's own text was corrected after the build: the server follows link chains of any length in both ways of searching; the server's `find` follows no links, and ede has the folders walked that they lead to, each once; BusyBox is of use and `grep --null` is not needed; `grep` gets the longest line of a query with line breaks; an early end of the server's programs is told; a follower compares its last 4 KiB with each round of new text, once more when the file stands still, and stays with a renamed file until that stops growing, for five looks at most. |
| 10 | this file, decisions 20 and 23 | The choices made while building stage 10 are added to decision 23. Decision 20 said that Export Retained Copy writes to this computer; for a file followed on a server it writes to that server, as stage 10 says. |
| 11 | [11](11_quit_and_reopen.md#implementation-notes-and-amendments) | The stage's own text was corrected after the build: the question at Quit names a file as `/etc/nginx/nginx.conf on web1`; a missing stored file is told when its Tab is shown and does not refuse the profile; damaged edits stay until the user discards them or keeps newer ones; the third stored file is there only when it is another text than the kept one; Discard keeps its place in the question at Quit when the connection comes or goes; which of the two questions a closing Tab asks. The copy of a large unnamed Tab waits for the disk every 8 MiB (measured first, as an older point asked). |
| 11 | [07](07_server_files.md#commands-and-where-things-open), [08](08_dropped_connections.md) | Their texts for the time before stage 11 are replaced: a Session that comes back waits for Reconnect, and Quit offers Keep Edits while the server is not connected. |
| 11 | this file, decision 24 | The choices made while building stage 11 are added to the decision. |
| 12 | [06](06_logging_in.md#from-the-final-checks), [07](07_server_files.md#from-the-final-checks), [09](09_server_folders.md#from-the-final-checks), [10](10_server_search_and_follow.md#search), [11](11_quit_and_reopen.md#from-the-final-checks), [11a](11a_save_all.md#from-the-final-checks), [11b](11b_unsaved_edits_after_a_crash.md#from-the-final-checks) | What the final reviews and checks corrected is listed in each file. No approved rule and no decision of the user is changed. |
| 12 | [12](12_final_checks.md#implementation-notes-and-amendments) | The version becomes `0.5.0` with the pull request of the stage. The user approves the feature by merging `feat/ssh-and-unlimited-tabs` into `main`, and runs the test plan on that pull request. |

## Validation record

- Design checked against `main` at `49f8224` (`0.4.0`): the code paths
  named in the stage files were read, and the measurements under
  [Implementation research](#implementation-research) were made on that
  revision and with OpenSSH 9.6p1.
- Baseline, 2026-12-24: `cargo test --workspace --locked` with `ulimit
  -Sn 256` on `49f8224`: 1,647 tests passed, none failed.
- Approval, 2026-12-22: the user approved the rules.
- Approval, 2026-12-24: the user accepted the mockups and approved the
  staged plan, with decisions 6 to 13.
- Specification review, 2026-12-24: two separate reviews of the committed
  draft, one of stages 01 to 04 and one of stages 05 to 12 with this
  overview, each with experiments on `0.4.0` and OpenSSH 9.6. They
  reported 6 blocking, 19 major and 23 minor findings. Every one was
  corrected in the stage files; where a correction is a choice, it is in
  the table of decisions 14 to 24 above.
- Second review, 2026-12-24: two reviewers who had not seen the draft
  before read the corrected files, again with experiments. They found no
  blocking fault, 11 major and 18 minor points: among them a damaged
  length in the saved Tab list, the result list and Replace All against
  the open-files target, a sleeping Tab that is moved or changed by
  another Instance, a jump host's refusal read as "unreachable", a
  remembered password that could reach a jump host, and a folder swapped
  above the one being deleted. All were corrected in the stage files. One
  is the user's to decide and is listed under Open.
- Third review, 2026-12-24: one reviewer inspected the second round of
  corrections, with ssh servers of their own. The storage stages held.
  In the SSH stages the corrections had opened three faults: through a
  jump host a server's banner could decide the result; a command's exit
  status 255 was taken for a lost socket; `.git` behind a link was
  searched on a server. Each was corrected and the first two were tried
  with real `ssh` before they were written down, together with 8 smaller
  points.
- Fourth review, 2026-12-24: one reviewer tried to break that last
  correction with servers of their own. It held for the server itself. A
  jump host's banner could still decide when the server behind it did
  not greet, and a long attempt could push the "server answered" line
  out of the kept text. Corrected: text from the way to a server can
  only stop the tries, and what ede must know of an attempt is noted
  when its line arrives.
- Decision, 2026-12-24: the user decided the point that the second
  review had left open: kept edits can overwrite a file that changed on
  the server (decision 25). Stage 11 was amended before it was built.
- Save All, 2026-12-29: the user had confirmed it for `0.5.0` on
  2026-12-25, after the stages were written, and no stage had it. It became
  [stage 11a](11a_save_all.md), so that stage 12 stays a stage without new
  behaviour.
- Unsaved edits after a crash, 2026-12-29: the user took back a point of the
  approved plan (decision 28). It became [stage
  11b](11b_unsaved_edits_after_a_crash.md), after Save All and before stage 12,
  which stays a stage without new behaviour. It replaces what stage 11 says
  about a crash.
- Stages: see each stage's validation record.
