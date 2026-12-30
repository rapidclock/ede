# 12 — Final checks

Stage version `0.5.0-dev.12`, then `0.5.0` at finalization. Base
`feat/ssh-and-unlimited-tabs` with stages 01 to 11 and 11a merged. Implementation
branch `stage/final_checks`.

## Outcome

The complete feature is verified on one candidate revision: in real
terminals, against real servers on Linux and macOS, over a network that
really drops, and against the previous release. The README describes all
of it. Defects and small refinements found here are fixed in this stage
and recorded below. After the final review and the user's approval the
version becomes `0.5.0`; the user merges `feat/ssh-and-unlimited-tabs`
into `main` and publishes.

No new behaviour is designed in this stage. A finding that would change a
rule the user approved stops the work on it until the user decides.

## Environments

- **This computer:** a Mac with Terminal.app (mouse reporting on) and
  iTerm2 when available; Ubuntu with Ptyxis or GNOME Terminal; tmux on
  either. One dark and one light palette each.
- **Servers:**
  - a Linux server with OpenSSH, reached over a real network;
  - a Mac with Remote Login on, as a server whose file system ignores
    capital letters;
  - on one of them: an account that logs in with a key in ssh-agent, a key
    with a passphrase, an account with a password only, an account that
    allows only file transfer (`ForceCommand internal-sftp`), and a second
    server reached through the first as a jump host, once with a key the
    jump host accepts and once with one it refuses;
  - a host entry in `~/.ssh/config` with `User`, `Port`, `IdentityFile`
    and `ServerAliveInterval`, one with `RemoteCommand`, and one reached
    with `CanonicalizeHostname` or a `Match final` block;
  - an account whose start-up file on the server prints a line;
  - where one can be had, a computer or container with OpenSSH 8.4 (ede
    says it is too old) and one with 8.5 or 8.6 (the oldest it accepts).
- **A laptop** that can sleep and can lose its network (Wi-Fi off, and a
  change from one network to another).
- An `ede 0.4.0` binary built from `main` at `49f8224` for the
  cross-version checks.
- Isolated `EDE_STATE_DIR` and `XDG_CONFIG_HOME`, and fixture files made
  by a script kept in this stage's notes: 2,000 small source files, one
  file of about 200 MiB, files with wide-character names, a folder tree of
  5,001 entries, a log that grows.

Checks that need the user's computers or servers are run by the user, or
by a session on the user's computer; the record says who ran each and on
what. Everything else is run by the implementer.

## Live scenarios

Each is run on the candidate revision and recorded with the terminal, the
server and the result.

**Unlimited Tabs**

- L1. Open 2,000 files in one Session from the command line. Text shows
  within 0.5 seconds; the strip counters, the arrows and the Tabs pane are
  right; ede idles like a Session of 10 Tabs.
- L2. Visit 40 Tabs in turn, editing each; return to the first: text, undo
  history, carets, selection and scroll position are as left. No mark or
  delay shows which Tabs slept.
- L3. The Tabs pane filter: type, navigate, Multi Select with the filter,
  clear, with mouse and keys.
- L4. Find and Replace All across the 2,000-Tab Session; Undo in several
  Tabs.
- L5. Quit and reopen with 2,000 Tabs; a second window on the same
  Session; a crash (`kill -9`) and the next start: no working files left,
  first text within 0.5 seconds.
- L6. `ede 0.4.0` on that profile: refused with `Session has too many
  ordinary tabs`. On a profile that 0.5.0 used and left without more than
  150 Tabs or a server's Session: opens. `ede 0.5.0` while `0.4.0` has the
  profile open: refused with its text, and 0.4.0 then still saves.

- L6a. Save All after a Replace All over the 2,000 Tabs, with one file
  changed by another program meanwhile: the list names it alone, and the
  time is recorded. Quit with unsaved files in two Sessions: two questions
  with Save All.

**SSH settings and logging in**

- L7. Settings > SSH: hosts of the real ssh config are listed; add, edit
  and delete an ede target; Global options; a bad option shows ssh's own
  words; Values in effect match `ssh -G` typed in a terminal for three
  targets. The ssh config's bytes and times are unchanged afterwards.
- L8. Test on each account: ssh-agent (no question), passphrase (asked
  every time, no box), password, file transfer only, through the jump
  host. The jump host from the Mac with its default profile folder, whose
  path holds a blank, with the jump host as an ede target and as an ssh
  config host. With the key the jump host refuses, Test says that `ssh`
  could not log in on the way and names the jump host, and after a cut
  ede does not keep trying. A new server's
  question; Cancel; Accept. The account whose
  start-up file prints a line: Test reports commands correctly, and with
  a file transfer program that runs through that shell, the "prints text"
  result.
- L9. A remembered password: asked once, not again after a drop; gone
  after Disconnect and after quitting; asked again at the first login
  after the server's key was newly accepted. Search the profile, the
  settings folder and ede's ssh folder for it. On macOS and on Linux.
  The password is typed once and pasted once. On a Linux desktop, after
  a password was remembered: copy in ede and paste in another program,
  and the reverse, with the system clipboard of an X11 desktop. Stage
  06's check C14 could not try this on a test machine.
- L10. Replace the server's host key: the default refusal with its
  dialog; `StrictHostKeyChecking=no` with a key (warning shown) and with a
  password (refused with the text); `/dev/null` as well.

**Server files and folders**

- L11. Every row of "Where things open", from the menu and from the
  command line, with mouse and keys, in both terminals.
- L12. Edit and save files on the Linux and on the Mac server; a file
  changed there by another program before Save (conflict choices); a
  linked file; a file with a second hard link; a set-group-ID file; a
  file with an ACL on each server (refused); a file with an extended
  attribute (saved; the attribute is gone, as the README says); Save As;
  Save Copy to This Computer; a name with wide characters; names that
  differ only in capitals on the Mac server.
- L13. The 200 MiB file: open, edit, save; times recorded.
- L14. A folder Session on each server: expand, New File, New Folder,
  Rename with open Tabs inside, a rename that changes only capitals on
  the Mac server, Delete of a folder; a change made on the server
  appears; the 5,001-entry folder.
- L15. Pins, groups, moving Tabs between Sessions on the same target and
  the refusals, highlighting, line numbers, copy in a local Session and
  paste in a server's and back, with the system clipboard.
- L16. Folder search on the Linux server, on the Mac server and on the
  account that allows only file transfer; Replace All; cancelling a
  search of a large tree and quitting during one (no `find` or `grep` is
  left on the server); Follow Remote File on the growing log through a
  rotation, and for ten minutes on a busy log without a false "replaced".

**Dropped connections**

- L17. Wi-Fi off for 20 seconds while typing: the state word, no lost
  key, Reconnected; a Save made in between arrives.
- L18. Wi-Fi off for 15 minutes: the tries thin out as scheduled (watch
  the Sessions pane); Wi-Fi on: the next try, or switching to the Session,
  reconnects.
- L19. Close the laptop's lid for 10 minutes with a server Session open;
  open it: reconnected within seconds of waking, without a key press.
- L20. Change from one network to another; a save cut off by pulling the
  network during a 200 MiB save: after the reconnect ede reports the true
  outcome and the server's file is whole.
- L21. The drop time: set 10 seconds generally and 120 for one target;
  freeze the network (a firewall rule that drops packets) and time both.
- L22. A password-only server during a drop: reconnects with the
  remembered password; after Disconnect, Needs you and the dialog on
  Reconnect.

**Quit and reopen**

- L23. Quit with three server Sessions; reopen: dimmed, nothing connects
  (watch the server's log), Reconnect each from the pane and from the
  page.
- L24. Network off, edit two files, Quit, Keep Edits; reopen, Reconnect:
  the edits return; with one of the files changed on the server meanwhile,
  the status line says so, Save asks with Keep Editing in focus, Enter
  leaves the server's file as it is, and Overwrite puts the text over it.
  With the file changed once more while the dialog is open, Overwrite
  replaces nothing and asks again. With the server switched off for good:
  Save Copy to This Computer gets the kept text out.
- L25. Two windows on one profile, each with its own connection; quit
  one.
- L25a. Unsaved edits to a file here and to one on a server, then: close the
  terminal window; `kill -9`; switch the computer off without shutting it
  down (a virtual machine will do for Linux; on a Mac when the user allows
  it). After each the edits are back, on the server's file after Reconnect.
  Once with a second window open, which gets them within seconds. Once with
  the file changed by another program before the next start.

**Whole**

- L26. Corporate security software: on a computer with an endpoint agent
  (when the user has one at hand), logging in, remembering a password and
  quitting raise no alert and are not blocked. Recorded as run or not
  available.
- L27. A day of ordinary use by the user on their own servers, with
  whatever they notice.

## Performance

Measured on the candidate with the release build, against 0.4.0 where
0.4.0 can do it, and recorded:

| Measure | Bound |
| --- | --- |
| 2,000 Tabs: time to first text | 0.5 s |
| 2,000 Tabs: open descriptors while idle | under 100 |
| 2,000 Tabs: processor use while idle | at most 1.5 times that of 10 Tabs |
| 2,000 Tabs: memory | recorded |
| Adding a Tab to the catalog at 150, 2,000 and 5 × 2,000 Tabs | recorded; at most 1 ms at 5 × 2,000 Tabs, on the machine of [stage 02's measurement](02_saved_tab_list.md#changes-measured). Stage 02's own bound of 20 ms in CI stays |
| Local 200 MiB file: open, typing, Save, 64 MiB paste | at most 1.5 times 0.4.0 with its temporary folder on the same disk as the profile (stage 01's rule). Against 0.4.0 with a memory-backed temporary folder the open is recorded only: stage 01 measured 1.56 times and [kept the cause](01_working_files.md#speed-and-the-8-mib-sync) |
| Server file of 1 MiB and 200 MiB: open and save, on the real link | recorded with the link's round trip time |
| Folder of 5,000 entries on the real link | recorded |
| Reconnect after a 20 second cut | recorded |

A bound that is missed is a defect of this stage.

## Security review

A separate review of the whole feature, with the checks of the stages as
evidence, of these claims:

- No password, passphrase or one-time code is ever in a file, a command
  line, an environment variable or a message.
- ede never writes to the ssh config or to `known_hosts`; `ssh` does.
- Nothing typed by the user or sent by a server reaches a shell on either
  side except through the one quoting function, and nothing reaches `ssh`
  as an option.
- No `ssh` process that ede started and no socket outlives ede, with or
  without a command in flight. Stated exception: a shared connection that
  the user's own ssh config keeps open for a jump host
  (`ControlPersist`), which is `ssh`'s doing and the user's setting.
  Second exception, from
  [stage 06](06_logging_in.md#how-ede-connects): on macOS, when ede is
  killed during a login, that `ssh` stays until the server ends the
  login, which is 2 minutes later with the usual settings of `sshd`.
- A command on the server can only use the Connection; it can not log in
  by itself.
- Working copies, kept edits and ede's ssh folder are readable by the
  user only. The ssh folder's path is plain and short on every system.
- ede's helper answers only a program that the login's own `ssh` started.
  A remembered password is given only for the same target, server and
  question, at most once per attempt, only to the target's own `ssh`
  and never to a jump host's, and never in an attempt in which the
  server's key was newly accepted.
- A server can not choose which dialog ede shows: text it writes can
  neither open the New server nor the Passphrase dialog, and text printed
  before the login can not change the result ede reports or become a
  command that ede shows, directly or through a jump host. ede decides by
  what `ssh` itself reports, which reaches it apart from everything a
  server or another program writes.
- A server can not make ede write outside its own folders, or loop, or
  use unbounded memory. A server that accepts and drops is tried on the
  schedule's times, not faster.
- Deleting a folder removes only what was counted and enters only real
  folders in their place; the one gap that SFTP leaves is named in the
  README.
- What "Remember until ede closes" does and does not protect against is
  stated per system in the README, without a claim that goes further
  than the checks.

## README

A final pass over the whole README: every section that mentions the
150-Tab limit, temporary files, Open Remote File, Follow File, Sessions,
Quit, Settings and the upgrade notes; the new "SSH" section; the list of
what 0.5.0 does not do (a terminal inside ede, port forwarding, saving
with `sudo`, Windows servers, files of two places in one Session,
reconnecting by itself after reopening, remembering a key's passphrase,
keeping extended attributes and security labels when saving on a server,
remembering a jump host's password, writing over a file that changed
since it was opened). No reference to these
specifications. Every link resolves.

## Regression and handoff

- The full CI on Linux and macOS is green on the candidate, including the
  steps that stages 06 and 07 added.
- The stage tables of all stage files show their checks as run, or name
  the agreed deferral.
- A requirement trace in the Validation record: each numbered requirement
  and each approved rule of the [overview](overview.md), with the stage
  and the check or live scenario that shows it.
- `Cargo.toml` and the `ede` entry in `Cargo.lock` become `0.5.0` only
  after the final review and the user's approval, with no other change.

## Implementation notes and amendments

- **Adding a Tab to the catalog** (after stage 02). The draft's bound was
  "no growth with the number of Tabs beyond 2 times". Stage 02 measured
  0.13 ms at 150 Tabs and 0.36 ms at 10,000, which is 2.8 times. The time
  is under a millisecond, and what still grows is a look through records
  in memory, so the bound is an absolute one: at most 1 ms at 5 × 2,000
  Tabs.
- **The clipboard after a password was remembered** (after stage 06).
  On Linux, ede closes its process to other programs when it first
  remembers a password. Stage 06 tested that such a process still finds
  itself in `/proc`, where the clipboard's search for its terminal
  begins, and that the syntax helper still works. The X11 clipboard of
  the whole program needs a real desktop session, so L9 tries it.

## Validation record

Status: pending. Design draft; no check has been run.
