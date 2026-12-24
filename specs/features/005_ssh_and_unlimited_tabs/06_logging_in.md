# 06 — Logging in

Stage version `0.5.0-dev.6`. Base `feat/ssh-and-unlimited-tabs` with stage 05
merged. Implementation branch `stage/logging_in`.

## Outcome

ede can log in to a target. Every question `ssh` asks (a password, a key's
passphrase, a one-time code, whether to trust a new server) appears as an
ede dialog. A password or passphrase can be remembered until ede closes, in
memory only. A server whose identity key changed is handled as the user's
ssh options say. Each target's Settings page gets a **Test** button, which
is the only way to start a login in this stage; stage 07 opens files over
the same connection.

## Terms

- **Connection.** One login from one Instance to one target. All Sessions
  of that Instance on the target share it (from stage 07). Another Instance
  has its own.
- **Login attempt.** One start of `ssh` for a Connection, from the start
  to "logged in" or to its failure.
- **Question.** One request by `ssh` for an answer from the user.
- **Asked by the user.** A login attempt is *asked by the user* when a
  command of the user started it (Test here; Open Remote, Reconnect and
  Save later). The automatic reconnects of stage 08 are not.

## How ede connects

One `ssh` process per Connection carries the login. Its own channel is the
file transfer (SFTP); further channels, for commands on the server, are
opened through it without a new login.

```text
ssh -F GENERATED
    -o RemoteCommand=none -o RequestTTY=no -o ClearAllForwardings=yes
    -o ForwardX11=no -o PermitLocalCommand=no -o EscapeChar=none
    -o LogLevel=INFO
    -o ControlMaster=yes -o ControlPath=SOCKET -o ControlPersist=no
    [-l USER] [-p PORT]
    -s NAME sftp
```

- `GENERATED` is the file of [stage 05](05_ssh_settings.md#order-of-options).
  It is kept while the Connection lives, because the commands below read it
  too, and removed when the Connection ends. A change to a target in
  Settings takes effect at the next login.
- `ssh` gets its input and output from ede through pipes, its messages
  through a third pipe, and runs in a session of its own (`setsid`), so it
  has no terminal: it can neither draw on ede's screen nor read the
  keyboard.
- **Logged in** means: ede sent the SFTP greeting (`SSH_FXP_INIT`,
  version 3) and the server's answer (`SSH_FXP_VERSION`) arrived. The full
  SFTP client is stage 07; this stage sends only the greeting.
- A login attempt is ended by ede when 120 seconds pass without progress
  while no question is open. `ConnectTimeout 15` from stage 05 limits the
  time to reach the server.
- **Commands** on the server run as
  `ssh -F GENERATED -o ControlMaster=no -o ControlPath=SOCKET -T NAME sh`
  with the script on standard input. Measured: 0.01 s over a local
  connection, against 0.2 s for a new login. A login that allows only file
  transfer answers with exit status 1. This stage uses it for one probe
  (`echo`), which Test reports; later stages run `grep` and `stat` this way.
- **Ending.** ede closes the pipe to `ssh`; `ssh` exits by itself once its
  commands have ended. ede waits 2 seconds, sends `SIGTERM`, waits 1 second,
  sends `SIGKILL`. Commands in flight are ended the same way first.
- **When ede dies** (crash or `kill -9`), the pipe closes with it and `ssh`
  exits by itself. Measured: 2 seconds. No login outlives ede.

### The socket folder

`SOCKET` must be short: `ssh` adds 17 characters of its own, and the
system's limit is 104 bytes on macOS and 108 on Linux. ede allows 80.

- The folder is the first of these whose socket path is at most 80 bytes:
  `<profile>/instances/<instance id>/s/`, `$XDG_RUNTIME_DIR/ede-XXXXXXXX/`,
  `/tmp/ede-UID-XXXXXXXX/`, where `XXXXXXXX` is the start of the Instance id.
- It is created with mode 0700. A folder outside the profile must be new
  (`mkdir` fails if it exists; ede then tries the name with one more digit
  of the id, up to 8 times). Before every use ede checks, without following
  links, that it is a folder, owned by the user, with mode 0700.
- A socket is named by 8 random hexadecimal digits.
- When the folder is outside the profile, its path is written to
  `instances/<instance id>/sockets`. `maintenance::remove_instance` and the
  sweep of stage 01 remove the folder named there under the same checks,
  and only when its name has the form above.
- When no folder fits, logging in fails with `No place for ede's ssh socket:
  the paths are too long. Set XDG_RUNTIME_DIR to a short folder.`

## ssh's questions

`ssh` is started with `SSH_ASKPASS` set to ede's own program,
`SSH_ASKPASS_REQUIRE=force`, and two variables of ede's:
`EDE_SSH_ASK` (the path of a socket in the socket folder) and
`EDE_SSH_ASK_TOKEN` (32 random hexadecimal digits, new for each login
attempt). The rest of the environment is ede's own, so `SSH_AUTH_SOCK` and
with it ssh-agent work as in a terminal. Whenever `ssh` wants an answer it
starts that program with the question as its one argument.

**The helper.** `ede` started with both variables set and exactly one
argument does nothing but this, before any other start-up work:

1. Turns off crash dumps for itself.
2. Connects to the socket and sends the token, the value of
   `SSH_ASKPASS_PROMPT` (empty, `confirm` or `none`) and the question.
3. Waits for the answer. An answer is printed to standard output with a
   line break and the helper exits with status 0. A refusal, a closed
   socket or any error exits with status 1 and prints nothing.

Frames on the socket: `u32` length (big-endian, at most 16 KiB) then the
bytes. Request: token, prompt kind, question. Reply: one byte (`0` answer,
`1` no), then the answer. The Instance accepts a connection only when the
token belongs to a login attempt that is running, and answers each token's
questions one at a time. The socket folder is the access control; the token
ties a question to its Connection.

**Which dialog.** `ssh` does not say what kind of question it asks (the
prompt kind is empty for all of the ones below; verified with OpenSSH 9.6),
so ede goes by the text:

| The question | Dialog |
| --- | --- |
| Ends with `(yes/no/[fingerprint])? ` or `(yes/no)? ` | New server |
| Is `Please type 'yes', 'no' or the fingerprint: ` | New server, again |
| Starts with `Enter passphrase for ` | Passphrase |
| Ends with `assword: ` or `assword:`, any case of the `P` | Password |
| Prompt kind `none` | Notice (for example "Confirm user presence for key …"): the text and `[Cancel]`; closes when `ssh` ends the helper |
| Prompt kind `confirm` | The text with `[Yes] [No]` |
| Anything else | Other question |

**When a question is shown.** At once, over whatever is on screen, when the
login attempt was asked by the user. For any other attempt (stage 08) ede
answers a password or passphrase question from what it remembers and
refuses every other question; the attempt then ends as "needs you", and
stage 08 shows that. ede never answers the new-server question by itself.

All dialogs have the title `SSH: NAME · KIND`, where `NAME` is the target,
and the padding of one blank cell inside the left and right edges that the
Open Remote dialogs have. They are 72 columns wide, less on a narrow
terminal, and text wraps. Messages that `ssh` printed since its previous
question (for example `Permission denied, please try again.`) are shown
above the question, at most 4 lines, each starting with `ssh: `. Text from
`ssh` is shown without control characters.

### Password

```text
┌ SSH: web1 · Password ────────────────────────────────────────────────┐
│                                                                      │
│ rt@web1.example.com's password:                                      │
│                                                                      │
│ Password  ********                                                   │
│                                                                      │
│ [x] Remember until ede closes                                        │
│     Kept in memory only. Never written to disk.                      │
│                                                                      │
│ [OK]  [Cancel]                                                       │
└──────────────────────────────────────────────────────────────────────┘
```

- The second line is `ssh`'s question as it came.
- Typed characters show as `*`. Paste works. Ctrl+U empties the field.
  Tab moves between the field, the box and the buttons; Space toggles the
  box; Enter is OK; Escape is Cancel.
- The box is ticked at first. [Remembering](#remembered-until-ede-closes)
  says when the box is not offered.
- At most 1,024 bytes. The text is held only in the locked memory area. It
  is never in the undo history, the clipboard, a file or a message.

### Passphrase

The same dialog with the title `SSH: NAME · Key passphrase`, the field
`Passphrase`, the box **not** ticked at first, and one more line under the
box:

```text
│ Tip: ssh-add in a terminal gives the key to ssh-agent, and nothing   │
│ asks again.                                                          │
```

### Other question

For one-time codes and anything ede does not recognize. Title `SSH: NAME ·
Question`, `ssh`'s text, the field `Answer` (shown as `*`), the box `[ ]
Show what I type`, and `[OK] [Cancel]`. Never remembered.

### New server

```text
┌ SSH: web1 · New server ──────────────────────────────────────────────┐
│                                                                      │
│ ssh does not know this server yet. It says:                          │
│                                                                      │
│ The authenticity of host 'web1.example.com (203.0.113.7)' can't be   │
│ established.                                                         │
│ ED25519 key fingerprint is                                           │
│ SHA256:Wk8zq1mU0cF3o0y7m2s2vJm0l7cQy4i5Tq8e1b9aXnE.                  │
│ This key is not known by any other names.                            │
│                                                                      │
│ Compare the fingerprint with the one the server's administrator      │
│ gave you. If you accept, ssh saves the key and refuses to connect    │
│ if it ever changes.                                                  │
│                                                                      │
│ [Accept and Connect]  >Cancel<                                       │
└──────────────────────────────────────────────────────────────────────┘
```

- The middle part is `ssh`'s text as it came, without its last line (the
  question itself).
- **Cancel** has the focus at first. **Accept and Connect** answers `yes`;
  Cancel and Escape answer `no`.
- ede does not save the key anywhere: `ssh` does, in the file its options
  name. With `UserKnownHostsFile=/dev/null` it has nowhere to save it and
  asks at every login.

## Remembered until ede closes

- **What.** The answer to a Password or a Passphrase question, when the box
  was ticked and `ssh` then logged in or accepted the passphrase. Nothing
  else.
- **For whom.** It is kept for the server that `ssh -G` reports for the
  target (user, host name and port) together with the exact text of the
  question. It is given only to an `ssh` that this Instance started for
  that server, only for that same question, and at most once per login
  attempt.
- **Refused.** When `ssh` asks the same question again in the same
  attempt, or the attempt ends with a refused login after the remembered
  answer was given, the answer is wiped. An attempt asked by the user then
  shows the dialog; any other attempt ends as "needs you".
- **Not offered** when the target's `UserKnownHostsFile` in effect is only
  `/dev/null`: the server can not be recognized, so ede asks every time.
  The dialog shows the dim line `Not remembered: this target does not
  check the server's identity (UserKnownHostsFile=/dev/null).` in place of
  the box. Also not offered when the memory can not be locked: `Not
  remembered: this system does not allow locked memory.`
- **Wiped** when ede quits, when the user disconnects the target (stages
  08 and 11), when the server refuses it, and with **Forget** below. Wiping
  overwrites the bytes with zeros in a way the compiler can not remove.
- **Forget.** While something is remembered for a target, its Settings page
  shows `Remembered until ede closes: password  [Forget]` (or `passphrase`,
  or both) above the Server heading. An ssh config host's page shows it too.
- **Where.** One memory area of 16 KiB, created when a question dialog
  first opens. It holds the text being typed and up to 12 remembered
  answers; when full, the oldest goes.
  - It is kept out of swap (`mlock`).
  - On Linux it is left out of crash dumps (`MADV_DONTDUMP`), and when the
    first answer is remembered ede marks its process as not dumpable
    (`PR_SET_DUMPABLE` 0), which also stops other programs of the same user
    from reading ede's memory. Programs started by ede are not affected.
  - On macOS ede turns off crash dumps for itself (`RLIMIT_CORE` 0) at
    that moment. Other programs of the same user can still inspect ede
    there.
- **Not encrypted.** The answer travels from the area through the socket
  and the helper into `ssh`. It is never part of a command line, an
  environment variable, a file, the Session catalog, a working file or a
  message. The helper reads it into one buffer, writes it and overwrites
  the buffer.

## How a login attempt ends

ede keeps the last 8 KiB that `ssh` printed. A line counts only when it
starts at the beginning of a line. Whatever `ssh` printed last is shown with
ede's own sentence; ede never hides `ssh`'s reason.

| Sign | Result | Shown (Test, and later every login asked by the user) |
| --- | --- | --- |
| The SFTP answer arrives | Logged in | `Logged in to NAME as USER.` |
| The user chose Cancel or No | Cancelled | `Login to NAME cancelled` |
| `REMOTE HOST IDENTIFICATION HAS CHANGED` and `Host key verification failed.` | Changed key | The [dialog below](#a-changed-server-key) |
| `Host key verification failed.` otherwise | Not trusted | `ssh does not trust NAME:` and its line (for example `No ED25519 host key is known for web1 and you have requested strict checking.`) |
| `Permission denied`, `Too many authentication failures`, `Authentication failed` | Refused | `NAME refused the login:` and its line |
| `Bad configuration option`, `terminating,` | Bad options | `ssh refused the options:` and its line |
| `subsystem request failed` | No file transfer | `NAME does not offer file transfer (SFTP), which ede needs.` |
| `Could not resolve hostname`, `Connection refused`, `Connection timed out`, `Operation timed out`, `No route to host`, `Network is unreachable`, `Connection reset`, `Connection closed`, `kex_exchange_identification`, `Timeout, server`, `Broken pipe`, the 120 second limit | Unreachable | `Could not reach NAME:` and its line |
| Anything else | Other | `ssh stopped:` and its last line, or `ssh stopped without a message (status N)` |

Changed key, Not trusted, Refused, Bad options, No file transfer and
Cancelled are **final**: stage 08 never retries them by itself.
Unreachable is the only result it retries. Other is retried only when the
attempt was not asked by the user.

### A changed server key

`ssh` asks nothing in this case; it prints a warning and, unless the user's
options say otherwise, stops.

```text
┌ SSH: web1 · Server key changed ──────────────────────────────────────┐
│                                                                      │
│ The key that identifies web1 is not the one ssh saved earlier, so    │
│ ssh refused to connect. ede will not try again by itself.            │
│                                                                      │
│ This happens when a server is reinstalled. It also happens when      │
│ someone is in between you and the server. Ask the server's           │
│ administrator which it is. If the new key is right, remove the old   │
│ one in a terminal and connect again:                                 │
│                                                                      │
│   ssh-keygen -R web1.example.com                                     │
│                                                                      │
│ ssh: Offending ED25519 key in /home/rt/.ssh/known_hosts:12           │
│                                                                      │
│ [OK]                                                                 │
└──────────────────────────────────────────────────────────────────────┘
```

- The host in the command is the `hostname` that `ssh -G` reports, as
  `[host]:port` when the port is not 22.
- With `StrictHostKeyChecking` set to `no` or `off` in effect, `ssh`
  prints the warning and connects when a key or ssh-agent logs in. ede then
  reports `Logged in to NAME as USER. Warning: the server's key changed;
  your ssh options allow that.` and keeps the warning for the Connection
  (stages 07 and 11 show it with the Session).
- `ssh` turns password and one-time-code logins off in that case. A login
  that needed one ends as Refused with this text in place of the usual one:
  `The key that identifies NAME changed, so ssh turned password login off.
  If the new key is right, run: ssh-keygen -R HOST`.
- With `UserKnownHostsFile=/dev/null` as well, `ssh` has nothing to compare
  with and gives no warning. ede can not notice either; this is the user's
  choice, and the reason ede remembers no password for such a target.

## Test

A target's page gets `[Test]` beside `[Back]`; the page of an ssh config
host has it too.

```text
│[Back] [Test]                                                              [Save] [Discard] [Exit]│
```

1. Test uses the draft as it stands, saved or not. It first runs the check
   of stage 05; a refusal is shown as there.
2. The first content line of the page reads `Testing NAME…` and the button
   reads `[Stop]`. Questions appear as dialogs. Stop, or leaving Settings,
   ends the attempt as Cancelled.
3. On success ede runs the `echo` probe and shows two lines, then ends the
   Connection:
   - `Logged in to NAME as USER.`
   - `Commands on the server: allowed.` or `Commands on the server: not
     allowed (file transfer only). Folder search will read files instead.`
4. On failure the lines are those of the table above.

A test never shares a Connection: it logs in on its own with the draft's
values, even when a Session of this Instance is connected to the target.

## Code

- `src/ssh/connect.rs`: the socket folder, starting and ending `ssh`, the
  result table. `src/ssh/ask.rs`: the socket, the frames, the helper's
  entry point. `src/ssh/secret.rs`: the memory area. `src/ssh/sftp.rs`: the
  greeting only.
- [`src/bin/ede.rs`](../../../src/bin/ede.rs) calls the helper's entry
  point first in `main`, before arguments are read, as it does for the
  syntax and clipboard helpers. With only one of the two variables set, or
  another number of arguments, ede starts normally.
- Threads: `ede-ssh` per Connection (owns the `ssh` process and its three
  pipes), `ede-ssh-ask` per Instance (the socket), started when first
  needed. They report to the editor through events, as `ede-open` does.
- `nix` gains the features `mman` and `socket`. No new crate.
- `EDE_SSH_ASK` and `EDE_SSH_ASK_TOKEN` are removed from the environment of
  every other program ede starts.

## README

In the "SSH" section: how ede logs in (your `ssh`, your ssh-agent, your
`known_hosts`); the four dialogs; what "Remember until ede closes" does and
does not protect against, per system; the changed-key behaviour with the
three option combinations; Test.

## Acceptance and checks

A test fixture starts real `sshd` processes as the current user on
`127.0.0.1` with their own host keys, `Subsystem sftp internal-sftp` and
an `authorized_keys` file: one plain, one with `ForceCommand internal-sftp`
(file transfer only). Tests are skipped with a printed reason where `sshd`
is missing; CI has it on Linux and macOS. Questions that such a server can
not produce are asked by a stand-in `ssh` (a script that calls
`$SSH_ASKPASS`). A password login against a real server needs an account
with a password, which needs root: it is an ignored test,
`ssh_password_login`, run by a new step of the Linux CI job that creates
the account; macOS gets it in stage 12.

| Check | Criterion |
| --- | --- |
| C1 | **Key login.** Test on a target with a key file logs in, reports the user, `Commands on the server: allowed`, and leaves no `ssh` process and no socket. Against the file-transfer-only server it reports `not allowed`. |
| C2 | **New server.** With an empty known-hosts file the New server dialog shows `ssh`'s text. Accept logs in and the key is in the file; a second Test asks nothing. Cancel ends as Cancelled, the file stays empty. With `UserKnownHostsFile=/dev/null` the dialog comes at every Test. |
| C3 | **Passphrase.** A key with a passphrase: the dialog appears with the box not ticked; a wrong passphrase brings the dialog again with `ssh`'s message; the right one logs in. With the key in an ssh-agent started by the test, nothing is asked. |
| C4 | **Password** (stand-in, and `ssh_password_login` with a real server): the dialog, the box ticked; wrong then right; Cancel. |
| C5 | **Remembering.** After a login with the box ticked, a second attempt asks nothing. A remembered answer is given once per attempt: when the stand-in asks the same question twice, the second is not answered from memory and the answer is wiped. It is not given for another target, another user, another port or another question text. Forget wipes; quitting wipes (the area is all zeros before exit, checked through a test hook). With `UserKnownHostsFile=/dev/null` the box is not offered. With locking refused (limit set to 0 in the test) the second line is shown and nothing is remembered. |
| C6 | **The password is nowhere else.** With a remembered password of a unique 24-byte string, the test searches every file under the profile, the config folder, the socket folder and the test's temporary folder, plus the command line and environment of ede and of every `ssh` it started: no match. On Linux it also raises `RLIMIT_CORE`, ends ede with `SIGQUIT`, and finds no core file, or one without the string. |
| C7 | **Changed key.** After the server's host key is replaced: default options give the dialog with the `ssh-keygen -R` line and the result is final. With `StrictHostKeyChecking=no` and a key, the login succeeds with the warning. With `StrictHostKeyChecking=no` and a password only (stand-in), the result is Refused with the "turned password login off" text. With `/dev/null` as well, the login succeeds with no warning. |
| C8 | **Results.** For each row of the result table, a real cause where one exists (closed port, unknown host name, a key the server does not know, a bad option, a server without the SFTP subsystem, a server that accepts the connection and stays silent past a shortened limit) and a stand-in otherwise, gives the result and the text of the table. |
| C9 | **Attempts not asked by the user** (through the module's interface): a password question is answered from memory or refused; a new-server question is refused and the result is "needs you"; no dialog opens. |
| C10 | **Helper.** Started with one variable, or two arguments, ede runs normally. With both it prints exactly the answer and a line break, or nothing with status 1 on refusal, on a wrong token, and when the socket is gone. A frame over 16 KiB is refused. A second program connecting to the socket with a wrong token gets nothing. |
| C11 | **Socket folder.** Each candidate is chosen when the ones before it are too long (profile paths of 60, 90 and 200 bytes); mode 0700; an existing folder of another owner, a link and a folder with mode 0755 are refused; the `sockets` file names an outside folder and the sweep removes it after a killed Instance, and removes nothing whose name has another form. |
| C12 | **No leftovers.** After a normal quit with a Connection open, and after `kill -9` of ede, no `ssh` started by ede is alive 5 seconds later. |
| C13 | **No terminal for ssh.** A stand-in that writes to `/dev/tty` fails to open it; ede's screen is unchanged. |
| C14 | **Not dumpable, still working.** On Linux, after a password is remembered, the X11 clipboard tests and the syntax helper still work. |
| C15 | **Dialogs.** Interface tests of each dialog: layout with the padding, wrapping at 60 columns, focus order, keys, `*` for typed text, the `ssh:` lines, sanitized control characters, the Notice closing when the helper is ended. |
| C16 | A terminal test: Settings, a target for the fixture server, Test, accept the new server, see both result lines. |
| Regression | The commands of stage 05, and its checks C2, C4 and C8 again with a Connection open. |

Mutation checks:

- With "at most once per login attempt" removed, C5 fails.
- With the wipe on refusal removed, C5 fails.
- With the `/dev/null` rule removed, C5 fails.
- With the token check removed, C10 fails.
- With the owner and mode check of the socket folder removed, C11 fails.
- With `setsid` removed, C13 fails.
- With Changed key treated as Unreachable, C7 fails (the result is not
  final).

## For later stages

- Stage 07 builds the SFTP client on the Connection's pipes and opens
  Connections from Open Remote.
- Stage 08 adds the retry schedule on top of the result table and the
  "needs you" result, and the Disconnect command that wipes.
- The warning kept for a Connection after a changed key is shown by stages
  07 and 11.

## Validation record

Status: pending. Design draft; no check has been run.
