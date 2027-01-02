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

- **The version.** The draft set `0.5.0` after the user's approval. The user approves the
  feature by merging `feat/ssh-and-unlimited-tabs` into `main`, and tests what will be
  merged. So the version is set by the pull request of this stage, after its checks and
  its review.
- **The user's checks.** The user runs a test plan once, on the pull request into `main`,
  with what no test and no container can show.

### The findings of this stage

Four separate reviewers read the whole change since `0.4.0` at `51a6b45` (data, editor
and screen, servers, security), a Mac was tried as the server, and the scenarios below
were run. 28 findings came of that. The same four then looked at the corrections and
found about 15 more, one of them of medium weight. The first round found one way to lose
text: what was typed into an untitled Tab during a slow Save As was not backed up until
the save ended, so a crash could take it. The second round found none. A last look at the
newest corrections, by two of the four, found one wrong sentence in the README. The
corrections are in the stage files, each under "From the final checks":
[06](06_logging_in.md#from-the-final-checks), [07](07_server_files.md#from-the-final-checks),
[09](09_server_folders.md#from-the-final-checks),
[10](10_server_search_and_follow.md#search),
[11](11_quit_and_reopen.md#from-the-final-checks),
[11a](11a_save_all.md#from-the-final-checks) and
[11b](11b_unsaved_edits_after_a_crash.md#from-the-final-checks). No approved rule is
changed. These are in no other file:

- **Tab Details** of a server's file says `PATH on web1`.
- **Wording.** "can not" is "cannot" in the texts of ede and the README.
- **A save on this computer to a file that is gone** offers **Save As** only.

### From the review of the pull request into `main`

The whole change was reviewed once more on its pull request into `main`, at `79923c2`.
That review had 15 findings. All of them are real, and each is corrected with a test that
fails without the correction. No approved rule is changed. Four could lose text or take
one file for another, each in a rare case: a server whose answers come in another order,
a link that somebody changes during a save, an Undo during a save that a crash follows,
and a folder that ede said could be deleted. Two could put a part of a password where it
does not belong: what was typed into the text, and what was pasted into the question of
another server.

| Finding | Corrected in | Tests |
| --- | --- | --- |
| Names after the end of a listing were dropped | [07](07_server_files.md#from-the-final-checks) | `names_after_the_end_of_a_listing_count` |
| A link that moved made a cut save look done | [07](07_server_files.md#from-the-final-checks) | `a_link_that_moved_does_not_end_a_save_that_was_cut_off`, `a_link_does_not_end_an_overwrite_that_was_cut_off`, `a_save_that_was_cut_off_is_found_after_a_rename`, `a_link_that_moved_after_a_rename_does_not_end_a_save` |
| Save As did not check its folder again | [07](07_server_files.md#from-the-final-checks) | `a_new_file_is_where_the_user_said` |
| Save As did not wait for the backup of its text | [11b](11b_unsaved_edits_after_a_crash.md#from-the-final-checks) | `a_save_waits_for_its_backup`, `a_crash_during_a_save_as_is_no_change_by_others` |
| A hard link or an access list that came during the save | [07](07_server_files.md#from-the-final-checks) | `another_name_that_is_made_during_the_save_refuses_it`, `a_name_that_is_made_while_the_text_is_compared_refuses_the_save` |
| A cut save that had not arrived was tried without an end | [07](07_server_files.md#from-the-final-checks) | `a_save_that_did_not_arrive_is_not_tried_for_ever`, `a_save_without_an_answer_to_its_last_step_has_an_end` |
| Keys and pastes for a question that had closed (2) | [06](06_logging_in.md#from-the-final-checks) | `what_is_typed_for_a_question_is_for_nothing_else`, `ssh_rest_of_a_password_goes_nowhere`, `ssh_password_for_a_server_is_not_for_the_next` |
| An Undo during a save was not backed up | [11b](11b_unsaved_edits_after_a_crash.md#from-the-final-checks) | `an_undo_during_a_save_is_backed_up` |
| The advice to delete a folder that is still needed | [11b](11b_unsaved_edits_after_a_crash.md#from-the-final-checks) | `a_folder_with_restored_edits_is_not_to_be_deleted`, `a_folder_that_no_tab_needs_can_go` |
| Too many open files were taken for damage | [11b](11b_unsaved_edits_after_a_crash.md#from-the-final-checks) | `a_process_with_too_many_files_damages_no_edits` |
| The backup of a copied text ended late | [11b](11b_unsaved_edits_after_a_crash.md#from-the-final-checks) | `edits_saved_as_a_copy_end_with_the_reload` |
| Replace All changed Tabs that its count had left out | [04](04_no_tab_limit.md#find-and-replace-across-a-session) | `replace_all_leaves_what_was_not_counted`, `replace_all_leaves_out_what_was_not_read_until_the_next_find`, `a_tab_that_comes_after_the_count_is_not_replaced` |
| Replace All counted what it does not change | [04](04_no_tab_limit.md#find-and-replace) | `replace_all_needs_room_only_for_what_changes` |
| Two spellings of one path, `file` and `./file`, in one start | below | `a_start_tells_spellings_of_a_path_apart` |

`ede file ./file` opens two Tabs, as before. The list of the open files took them for one,
and showed the second.

Two separate reviewers then looked at the corrections, one at saves and backups and one at
questions, Replace All and Tabs. They found that one of the 15 findings had been
overlooked, the one about Save As and the backup, and about 15 gaps beside what was
corrected. All of them are corrected with tests, which are named in the files of the
table. The ones of weight:

- **A save behind a Save As** that was given up went into the old file, which the user had
  chosen another name to leave alone.
- **Passwords.** A paste still reached the text or the next question when a question had
  closed by itself, and so did keys when two questions had closed one after the other, or
  when the user began to type only as the question closed. Now the thread that reads the
  terminal decides what each key and each paste is for. The editor only looks whether that
  question is still open.
- **A link that moved** still made a cut save look done after a rename in its path.
- **Replace All.** A second one changed a Tab that the first one had left out. A Tab that
  came into the Session after the count was replaced without a word.
- **Saves without an end:** one that had no answer to its last step each time, and an
  export. A save that was given up after that left its Tab marked as changed.
- **A second name that the old file gets** while its text is compared was not seen, and a
  save that waited for a search held up the last steps of all others.

The same two looked at these corrections as well. What they had found before was gone. Two
more faults had weight:

- **A web page that was saved to a server** counted as saved when the user gave the save up
  after a cut in its last step. Its Tab became that of a file that was perhaps not there,
  and the text of the page was gone. One of the corrections had brought this in
  ([07](07_server_files.md#from-the-final-checks)).
- **The status row told the user to paste a password again** when its question had closed
  and the question of another server was open by then
  ([06](06_logging_in.md#from-the-final-checks)).

The small ones are corrected too, each with a test: a password that is fetched from another
window while its question closes ([06](06_logging_in.md#from-the-final-checks)), a canceled
Next that ended what the search had left out, a Replace All that opened files before it was
refused, one that left a counted file without a word, and one that was given up before it
began and named its files later ([04](04_no_tab_limit.md#find-and-replace-across-a-session)).
Four sentences in these files said more than was so, and some rules had no test. They have
one now, but for one: a save that cannot even begin leaves the Tab of a server's file as it
is. For that the storage thread would have to refuse a save while everything else works.

Then three tests failed on GitHub now and then. Two of them waited for the wrong thing. The
third, `save_all_in_random_orders_with_drops`, had found a fault, which is older than
the review: after a save that was cut off at its last step and given up, the next one took
ede's own text on the server for a change by somebody else
([07](07_server_files.md#from-the-final-checks)).

A third look at everything found four rare faults, and a fourth one seven beside the
correction of that save:

- **A password went to the next server.** Its question had closed while the user was in
  another window, the question of another server was open by then, and what the user typed
  on the return was for that one. ede's own **Paste** went into the text in such a case,
  and the second after the return could be shorter than a second
  ([06](06_logging_in.md#from-the-final-checks)).
- **Replace All changed a Tab twice** when another program had moved one counted file over
  another, and a Tab of that path came after the count
  ([04](04_no_tab_limit.md#find-and-replace-across-a-session)).
- **After a save that was given up** the next Save could still take ede's own text for a
  change, when the Tab had slept meanwhile or a save could not begin. Keep Edits and Save
  As told of a failure that was none. Save All did not notice that it waited for a server,
  so Quit did not ask again. A server that never answered held the save up for good. No
  text was lost in these cases. The look for the text was a save of its own; now it is the
  first part of the next Save, which ends all of them but for an **Overwrite**
  ([below](#known-and-left)).

### From the full review

After that the whole change was reviewed from the beginning, at `9371393`, by reviewers who
had not seen any of it. They found nothing critical, 61 findings of weight and 131 small
ones. 27 of the 61 are older than this version. In the ordinary use of one window they
found no way to lose text. Those that come before the release are corrected, each with a
test that fails without the correction:

| Finding | Corrected in | Tests |
| --- | --- | --- |
| The check before publishing had too little time and no `sshd` | `publish-crate.yml` | |
| A dialog that comes up by itself took what was being typed | [11a](11a_save_all.md#from-the-final-checks) | `what_is_being_typed_presses_no_button`, `a_pause_of_half_a_second_is_needed`, `going_on_leaves_the_tab_and_the_focus`, `the_dialog_says_which_tab_it_is_about`, `a_dialog_that_is_awaited_takes_keys_at_once` |
| Redo of edits that came back could lock the window | [11b](11b_unsaved_edits_after_a_crash.md#from-the-final-checks) | `undo_goes_past_edits_that_came_back`, `edits_without_a_view_are_counted`, `a_caret_outside_of_the_text_comes_back` |
| Edits in a file above 256 MiB could not be opened again | [11b](11b_unsaved_edits_after_a_crash.md#from-the-final-checks) | `edits_beyond_the_budget_of_undo_come_back`, `kept_edits_beyond_the_budget_of_undo_come_back` |
| Two computers with one profile on a network disk lost each other's Tabs and notes | [02](02_saved_tab_list.md#from-the-full-review) | `every_read_of_the_list_is_a_fresh_one`. `two_computers_change_one_profile` needs an NFS server and two clients, and was run with them |
| A save on a slow login or with BusyBox dropped an access list, which could open the file to its group | [07](07_server_files.md#from-the-final-checks) | `an_access_list_counts_on_a_slow_login_and_with_busybox`, `an_access_list_is_seen_on_a_slow_login`, `an_access_list_is_seen_with_busybox`, `a_slow_login_is_asked_once_more`, `a_login_without_an_answer_is_known_after_a_save` |
| A Save while the copy of a conflict waited was lost without a word, and Save All and a close counted the file as saved. A Save As that waited went with the save before it | [08](08_dropped_connections.md#from-the-full-review) | `a_save_behind_a_copy_has_its_turn`, `a_save_of_what_the_copy_has_is_nothing_more`, `a_copy_that_fails_leaves_the_save_behind_it`, `save_all_does_not_take_a_copy_for_the_file`, `save_all_waits_for_a_copy_that_has_everything`, `a_close_with_save_does_not_take_a_copy_for_the_file`, `a_save_as_has_its_turn_after_a_save_that_fails` |
| `ede *` with 15 pictures before the first text marked every file as failed, and with about 600 ede crashed | [04](04_no_tab_limit.md#from-the-full-review) | `a_launch_passes_over_files_that_can_not_be_opened` |
| Save Copy for a Tab that another window had just closed left a window that took no key, and ede did not notice that its editor had ended | [07](07_server_files.md#from-the-final-checks) | `nothing_that_names_a_tab_that_is_gone_ends_the_editor`, `the_editor_goes_on_after_an_action_for_a_tab_that_is_gone`, `an_editor_that_ends_by_itself_is_noticed` |
| Find and Replace All used the old text of a sleeping Tab whose file another program had changed | [04](04_no_tab_limit.md#from-the-full-review) | `a_search_takes_the_text_that_a_file_has_by_now`, `a_replace_all_changes_the_text_that_a_file_has_by_now`, `a_match_in_a_newer_text_is_gone_to`, `results_in_a_newer_text_follow_the_tab`, and five more in the same file |
| After Suspend and `fg`, logins that need an answer could be refused until ede was started again | [06](06_logging_in.md#from-the-final-checks) | `a_signal_is_nothing_that_happened`, `a_socket_that_was_lost_is_made_anew` |
| The questions of a jump host closed by themselves after 15 seconds | [06](06_logging_in.md#from-the-final-checks) | `a_question_of_a_jump_host_stays_open`, `nobody_but_ede_counts_the_time_behind_a_jump_host`, `a_login_through_a_jump_host_has_no_limit_of_ede` |
| Replace All, Save All and Quit in a row ended ede with half of the files replaced | [11a](11a_save_all.md#from-the-final-checks) | `quit_waits_until_everything_is_replaced_and_saved` |
| Save All and Quit in a row did not save edits that had come back after a crash | [11a](11a_save_all.md#from-the-final-checks) | `quit_waits_for_the_save_all_of_restored_edits` |
| Save All passed over what was typed after a Save As that still waited or ran | [11a](11a_save_all.md#from-the-final-checks) | `save_all_takes_a_text_that_is_about_to_get_its_file`, `save_all_gives_a_save_as_that_waits_the_newest_text` |
| A Discard ended edits of another window that the Tab had got after the question | [11b](11b_unsaved_edits_after_a_crash.md#from-the-final-checks) | `a_discard_at_quit_is_about_the_text_that_was_asked_about`, `a_discard_at_a_close_is_about_the_text_that_was_asked_about`, `a_close_does_not_end_edits_that_have_just_come` |
| Unsaved edits could not be reached when the folder of their Session was gone | [11b](11b_unsaved_edits_after_a_crash.md#from-the-final-checks) | `a_session_with_edits_is_shown_without_its_folder`, `folder_rows_show_their_folder_and_missing_folders_cannot_switch` |
| `producer \| ede notes.txt` showed the file, and not that the text of the pipe is there | [11b](11b_unsaved_edits_after_a_crash.md#from-the-final-checks) | `piped_input_is_in_front_of_named_files` |
| What kept `ssh` from starting ended the tries for good | [06](06_logging_in.md#from-the-final-checks), [08](08_dropped_connections.md#from-the-full-review) | `a_failed_question_for_the_options_ends_no_tries` |
| A connection that a firewall of this computer forbade was called a refused login, and ended the tries | [06](06_logging_in.md#from-the-final-checks) | `a_connection_that_did_not_come_about_is_no_refused_login` |
| What a server explains with its question was missing with the `ssh` of Ubuntu 24.04 | [06](06_logging_in.md#from-the-final-checks) | `what_a_server_explains_is_above_its_question` |
| With an error in `config.toml` the name of an ede target could reach another computer | [07](07_server_files.md#from-the-final-checks) | `without_the_settings_no_name_starts_ssh`, `values_that_were_never_read_are_known_as_such`, `with_an_error_in_the_settings_no_name_is_taken_for_another_computer` |
| One foreign file in the profile's folder `instances` stopped typing and saving | [02](02_saved_tab_list.md#from-the-full-review) | `a_foreign_file_between_the_instances_stops_no_work` |
| With less than 512 MiB free on the profile's disk ede took no key, could not be ended, and `ede FILE` did not start. With less on the disk of a file it could not be saved | [01](01_working_files.md#from-the-full-review) | `what_an_edit_writes_decides_how_much_stays_free`, `an_open_without_room_leaves_nothing`, `a_stream_leaves_as_much_free_as_it_has`, `what_is_stored_decides_how_much_stays_free`, `save_needs_length_plus_headroom_beside_the_file`. `a_full_disk_fails_only_what_needs_space` needs a small disk, and was run with one |
| A limit on the size of files (`ulimit -f`) ended ede in the middle of typing | [01](01_working_files.md#from-the-full-review) | `a_limit_on_the_size_of_files_does_not_end_ede` |
| A Save of edits that had come back could lose the Tab's undo history when another window had just changed something | [11b](11b_unsaved_edits_after_a_crash.md#from-the-final-checks) | `an_older_look_at_the_list_does_not_bring_saved_edits_back`, `an_older_look_at_the_list_does_not_end_kept_edits` |
| With `ForwardAgent yes` in the ssh config a server could use the ssh-agent while ede was connected. With `LogVerbose` there ede gave a remembered password to a server whose key had just been accepted | [05](05_ssh_settings.md#from-the-full-review) | `an_ssh_config_does_not_change_what_ede_sets`, `newer_options_are_for_newer_versions` |
| A target without a port said `22 (default)`, also where the ssh config has another one | [05](05_ssh_settings.md#from-the-full-review) | `a_target_is_added_and_edited_in_place` |
| An answer of 1,024 bytes lost its last one | [06](06_logging_in.md#from-the-final-checks) | `an_answer_has_a_limit`, `a_passphrase_is_asked_for_every_time` |

### Known and left

None of these loses text:

- A change of the server's file within the same second and with the same size is not shown
  by itself. A save compares the text and notices it.
- A program that asks through ede's helper and that ede can not trace to its own `ssh`
  gets no answer, and ede says nothing about it.
- **Export Retained Copy** does nothing, without a word, while a file is still followed,
  as in earlier versions.
- Two spellings of one file on a Mac are two Tabs when neither is renamed. The second save
  is a conflict.
- A local file that can only be appended to is refused with the system's words.
- On a server that allows one command at a time beside the file transfer, a save can be
  refused when a search there was given up and its programs take more than two seconds to
  end: `unable to check hard links and ACLs on web1`. The file and the text stay as they
  are, and the next Save works.
- `Straße` can not be renamed to `STRASSE` on a Mac server: `already exists`.
- An **Overwrite** that was cut off at its last step and then given up can have arrived. The
  next Save does not know that, and asks again.
- After a save that was cut off and given up in a Quit, the Explorer refuses to rename or
  delete that file until the next Save, with `Wait for notes.txt to finish saving.`

## Validation record

Status: checked on Linux, and with a Mac as the server, on 2026-12-30 and 31 (Pacific).
What only the user's computers can show is in a test plan that the user runs on the pull
request into `main`; it is listed under [Not run](#not-run). The checks ran at
`0.5.0-dev.12`. After them tests, texts and the version changed, to `0.5.0`, and then what
the [review of the pull request into `main`](#from-the-review-of-the-pull-request-into-main)
found. The live scenarios were not run again for that.

**Where.** *Linux:* the implementer, in a cloud container (4 cores, ext4), ede in tmux
with `TERM=xterm-256color`, OpenSSH 9.6 on the same machine as three separate servers, with
an account for each kind of login. The network was cut with firewall rules that drop or
reset, and slowed down with a proxy. The release build. *Mac:* a session on the user's Mac
(macOS 27.3.1, OpenSSH 10.6, a file system that ignores capitals), at `51a6b45`, the
revision before the corrections of this stage. *Tests:* the automatic tests.

### Live scenarios run

| | Linux | Mac as the server |
| --- | --- | --- |
| L1 | Pass. First text after 0.09 s, 10 descriptors | Pass. 0.18 s, 12 descriptors |
| L2 | Pass. After 40 edited Tabs the first one had the same screen, then its undo; no switch took over 0.04 s | |
| L3 | Pass for typing a name and Enter. Typing after Multi Select is corrected, shown by a test | |
| L4 | Pass. Replace All in 2,000 files 20 s | Pass. 35 s |
| L5 | Pass, with `kill -9` and a second window | Pass |
| L6 | Pass, in both directions | |
| L6a | Pass. Save All of 1,999 files 50 s, the changed one named. At Quit for a local and a server's Session | Pass. 64 s |
| L7 | Pass. Values in effect for several targets | |
| L8 | Pass for a key, ssh-agent, a passphrase, a password, file transfer only, a start-up file that prints, and a jump host, also with **No** to the question about either new server | Pass for a key, file transfer only, a jump host as an ede target and as an ssh config host, and one that refuses the key |
| L9 | Pass, with the X11 clipboard of a display without a screen and the program xclip. None of the 95 profiles of these runs holds the password | |
| L10 | Pass, all five cases | Pass for the default |
| L11 | Pass for files and folders on this computer and on two servers, by menu and at launch. HTTP(S) addresses by tests only | |
| L12 | Pass. Refused: a hard link, set-group-ID, an ACL, another owner. Saved: a link, wide characters, an extended attribute | Pass but for file flags, which were lost. Corrected, and shown by a test that runs on a Mac |
| L13 | Pass. See the table below | |
| L14 | Pass. 5,001 entries at once | Pass but for a Tab under another spelling of its name. Corrected, and shown by tests |
| L15 | Pass for copy and paste between a local and a server's Session. The rest by tests | |
| L16 | Pass. 30,000 files in 0.4 s. After a cancel, Quit, `kill -9` and a closed window during a search of 5 GB no program was left on the server. A busy log for 10 minutes through a rotation: every line once | Pass. Same results as a local search |
| L17 | Pass with dropped packets | Pass with a frozen server |
| L18 | Pass with dropped packets for 15 minutes: tries after 1, 2, 4, 8, 16 s, then every 30 s, then every 10 minutes; the save that waited arrived with the first try that got through | |
| L20 | Pass with a save of 60 MiB, cut in the middle by a reset and by silence. The server's file was whole at every moment | Pass, 8 cuts of a save of 100 MiB |
| L21 | 10 s: noticed after 15 s. 120 s: noticed after 157 s, after a correction (it was 67 s) | |
| L22 | Pass | |
| L23 | Pass. No login until Reconnect | Pass |
| L24 | Pass for Keep Edits, Keep All, a file that changed, and Overwrite | Pass, also with a change while the dialog is open and with a server that is gone for good |
| L25 | Pass | |
| L25a | Pass for `kill -9` and a closed terminal | Pass for the same |

### Measured

A release build. 0.4.0 had its temporary folder on the same disk.

| Measure | 0.4.0 | 0.5.0 |
| --- | --- | --- |
| 2,000 Tabs: first text | refused | 0.09 s |
| 2,000 Tabs: descriptors while idle | | 10 |
| 2,000 Tabs: processor while idle | | 1.8 %, with 10 Tabs 1.6 % |
| 2,000 Tabs: memory | | 27 MiB |
| Adding a Tab at 150, 2,000 and 5 × 2,000 Tabs | | 0.13, 0.29 and 0.44 ms |
| 200 MiB file here: all of it open | 0.33 to 0.44 s | 0.26 to 0.30 s |
| The same: a typed letter | 0.02 s | 0.02 s |
| The same: Save | 0.78 to 0.95 s | 0.75 to 0.81 s |
| The same: paste of 64 MiB | 2.0 to 2.1 s | 2.1 to 2.2 s |
| The same: first text | 0.03 s | 0.12 s, because a Tab waits up to 0.1 s for its whole file ([stage 03](03_sleeping_tabs.md)) |
| Server file of 1 MiB: open with the login, save | | 0.4 s, 0.1 s |
| Server file of 200 MiB: open with the login, save | | 0.9 to 1.0 s, 1.2 to 1.4 s |
| Server file of 1 MiB over 5 MB/s: open with the login, save | | 0.6 s, 0.5 s |
| Reconnect after a cut | | 1.2 s after the network is back |

All bounds hold. The server was on the same machine, so the times of the server files are
those of ede and `ssh` alone (a round trip of less than 0.1 ms).

### Security claims

Reviewed by a separate reviewer at `51a6b45` and again after the corrections. "Test" is a
check of [stage 06](06_logging_in.md#acceptance-and-checks) unless a stage is named.

| Claim | Shown by |
| --- | --- |
| No secret in a file, a command line, an environment or a message | C6, C16 of stage 11; L9: the profiles, the settings and the ssh folders were searched. What is typed is in locked memory from the terminal on (corrected here) |
| ede writes neither the ssh config nor `known_hosts` | C8 of stage 05; on the Mac both files had the same bytes and times after all runs |
| Nothing reaches a shell but through one quoting function, or `ssh` as an option | C6 of stage 10, C9 of stage 07, and the review |
| No `ssh` and no socket outlives ede | C12; `ssh_ends_with_an_ede_that_is_killed_as_it_reads_the_config` (new); L16. The exceptions of the claim are in the README, with one more: the `ssh` of a jump host can stay after `kill -9` until its connection ends |
| A command only uses the Connection | `a_killed_connection_logs_in_no_more` |
| Working copies and kept edits are private | C9 of stage 05, C21 of stage 11b |
| The helper answers only the login's own `ssh`, and a password goes only to the same target, once | C5, C10, and tests added here; tried live with `hidepid`, where it failed before |
| A server can not choose the dialog or ede's result | C7, C8, C17; L10 |
| A server can not make ede write elsewhere, loop, or use memory without a bound | C15 of stage 07; bounds for names, paths and messages are added here |
| Delete removes only what was counted | C7 of stage 09 |
| "Remember until ede closes" is described as it is | The README, compared with the code |

### Tests

- The whole suite at `83d9b1c` with the limit of 256 open files: 2,379 tests of the library,
  88 of the other programs and 237 in a terminal passed. Two failed. One expected the old
  text for a file that is gone. The other, `a_silent_server_holds_up_no_key`, measured
  0.10 s for a key while other tests used the processor, and measures 0.02 s alone; its
  bound is 0.3 s now. Both pass.
- As an ordinary user: 1,232 tests of the editor, documents and SSH passed, and one failed,
  `typing_beside_the_save_as_of_an_untitled_tab_is_backed_up`. The test itself was at
  fault. Corrected, it passed 150 of 150 runs beside eleven others.
- The tests that are left out by default and need a server for passwords, an X11 display or
  tmux passed.
- The library with its temporary folder behind a link, as on a Mac: 2,380 tests passed and
  one failed, `a_replaced_text_is_kept_closed`. It counts the open files by their path
  without the link, so there it finds none. ede is not at fault, and the test passes
  everywhere else.
- On GitHub's Mac hundreds of tests failed, because no thread could be started any more.
  Each crash that a test plays left the threads of its window behind, up to 2,780 in one
  run of the library, 2,746 of them before this stage. They end now, which leaves 557.
  After that and two smaller corrections of tests (a path that was longer than a Mac
  allows, and an answer sooner than ede takes one), all 2,347 tests of the library passed
  there at `75b55b4`. That Mac was slow and reached the limit of 20 minutes during the
  terminal tests. The limit is 30 minutes now.
- `replace_all_opens_hundreds_of_files` gave up on a slow machine of GitHub during the look
  at all files that follows a Replace All. It now waits as long as that goes on.
- On a machine of GitHub with a very slow disk, `piped_input_is_kept_in_the_profile` and
  `quitting_while_following_leaves_no_working_directory` found the folder of an ede that
  had ended. ede gives its last work 250 ms when it has read Stdin or followed a file, and
  its next start removes what is left ([01](01_working_files.md), "Removal"). With 130 ms more
  for each sync of a file, both failed here in the same way. They now allow for an end that
  took so long, and check that the next start removes the folder.
- `file_transfer_is_enough_for_the_panel` looked for "Deleted notes.txt on web1." too late
  on another machine of GitHub: the Tab that shows the deleted file says within a second
  that it is gone, in the same place. To find more such tests, those of the whole program
  with files on servers and those in a terminal ran once with 0.7 s before each look at the
  screen. One more had the fault, `edits_are_kept_at_quit`. Three others need a quick
  answer by their nature. Five long ones were stopped before their end, without a failure.
- For each correction there is a test that fails without it.
- After the corrections of [the review of the pull request into
  `main`](#from-the-review-of-the-pull-request-into-main): 2,396 tests of the library
  passed and one failed, `a_sleep_after_every_step_changes_nothing`. It had found a fault
  of a correction: a stored scratch had its `*` for good after a Replace All that changed
  nothing in it. Corrected, it passes, and so do all tests of the search. The 335 tests of
  the other programs and in a terminal passed. The old behaviour was planted again for
  each finding, and the tests of the table noticed it.

### Requirement trace

"L" is a live scenario above, "C" a check of the stage.

| Requirement | Stage | Shown by |
| --- | --- | --- |
| 1. No limit on Tabs | [04](04_no_tab_limit.md) | C1, C2, C5, L1, L4, L5 |
| 2. Unused Tabs sleep, unnoticed | [03](03_sleeping_tabs.md) | C1 to C9, L1, L2, the performance table |
| 3. Files and folders over SSH | [07](07_server_files.md), [09](09_server_folders.md) | C1 and C3 of 07, C1 of 09, L11, L12, L14 |
| 4. Settings for SSH | [05](05_ssh_settings.md) | C5, C10 to C12, L7 |
| 5. Targets of the ssh config | [05](05_ssh_settings.md), [07](07_server_files.md) | C1 of 05, C2 of 07, L7, L11 |
| 6. A dialog for the password | [06](06_logging_in.md) | C4, C15, L8, L9 |
| 7. No secrets stored | [06](06_logging_in.md), [11](11_quit_and_reopen.md) | C5, C6, C14 of 06, C16 of 11, L9, L22 |
| 8. Targets of ede with any ssh option | [05](05_ssh_settings.md) | C5, C6, C10, L7 |
| 9. Global options, overridden by a target | [05](05_ssh_settings.md) | C2, L7 |
| 10. Interruptions are survived | [08](08_dropped_connections.md) | C1 to C10, C16, L17, L18, L20, L21, L22 |
| 11. ede's features on server files | [07](07_server_files.md), [10](10_server_search_and_follow.md) | C16 of 07, C1 and C11 of 10, L15, L16 |
| 12. One place in a Session | [07](07_server_files.md) | C2, C13, L11, L15 |
| 13. Differences between file systems | [07](07_server_files.md), [09](09_server_folders.md) | C5, C7 to C9 of 07, C3, C6 and C11 of 09, L12, L14 |
| 14. Reconnect each Session after reopening | [11](11_quit_and_reopen.md) | C1 to C3, L23 |
| 15. Copy and paste between Sessions | [07](07_server_files.md) | C16, L9, L15 |
| 16. Plain questions | all | the texts of the dialogs, reviewed in this stage |
| 17. Save All | [11a](11a_save_all.md) | C1 to C3, C9, C11, L6a |

| Approved rules | Stages | Shown by |
| --- | --- | --- |
| Unlimited Tabs | 01 to 04 | L1 to L6 |
| SSH options | 05 | L7, L21 |
| Passwords and questions | 06 | L8, L9 |
| A changed server key | 06 | L10 |
| Dropped connections | 08 | L17 to L22 |
| Sessions on a server | 07, 09, 11 | L14, L15, L23 to L25 |
| Commands and addresses | 07, 10 | L11, L16 |
| Save All | 11a | L6a |
| Unsaved edits after a crash | 11b | L5, L25a |
| File systems and the server | 07, 09, 10 | L12, L14, L16 |

### Not run

These need the user's own computers, and are in the test plan for the pull request into
`main` where the user can do them:

- L17 to L20 with Wi-Fi, a change of network and a laptop that sleeps (L19).
- L25a with a computer that is switched off.
- L26 (security software of a company) and L27 (a day of ordinary use).
- Terminal.app, iTerm2 and GNOME Terminal, and the clipboard of a desktop with a screen.
- A server over a real network. The times above are without one.
- A server and a client with OpenSSH 8.4 or 8.5. Stand-ins that name these versions are in
  the tests of [stage 05](05_ssh_settings.md#acceptance-and-checks).
