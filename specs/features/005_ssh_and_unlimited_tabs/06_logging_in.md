# 06 — Logging in

Stage version `0.5.0-dev.6`. Base `feat/ssh-and-unlimited-tabs` with stage 05
merged. Implementation branch `stage/logging_in`.

## Outcome

ede can log in to a target. Every question `ssh` asks (a password, a key's
passphrase, a one-time code, whether to trust a new server) appears as an
ede dialog. A password can be remembered until ede closes, in memory
only; a key's passphrase is never remembered. A server whose identity key changed is handled as the user's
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
  command of the user started it: Test here; later Open Remote (its
  dialog, and a server address given when ede is started) and Reconnect.
  Nothing else is. The automatic reconnects of stage 08 are not, and
  neither is a Save or any other use of a Session whose connection is
  down: those restart the automatic tries and never open a dialog. (One
  stand-in: until stage 08 is built, stage 07 lets a Save after a lost
  connection log in as if asked by the user.)

## How ede connects

One `ssh` process per Connection carries the login. Its own channel is the
file transfer (SFTP); further channels, for commands on the server, are
opened through it without a new login.

```text
ssh -F GENERATED -E LOG
    -o RemoteCommand=none -o RequestTTY=no -o ClearAllForwardings=yes
    -o ForwardX11=no -o ForwardAgent=no -o PermitLocalCommand=no
    -o EscapeChar=none -o LogLevel=DEBUG1 -o LogVerbose=none
    [-o StdinNull=no -o ForkAfterAuthentication=no]
    -o ControlMaster=yes -o ControlPath=SOCKET -o ControlPersist=no
    [-l USER] [-p PORT]
    -s NAME sftp
```

- `GENERATED` is the file of [stage 05](05_ssh_settings.md#order-of-options),
  in [ede's ssh folder](05_ssh_settings.md#edes-ssh-folder). It is kept
  while the Connection lives, because the commands below read it too, and
  removed when the Connection ends. A change to a target in Settings takes
  effect at the next login. The two options in brackets are given to
  OpenSSH 8.7 and newer.
- `SOCKET` is a file in the same folder, named by a letter and 8 random
  hexadecimal digits.
- `ssh` gets its input and output from ede through pipes and runs in a
  session of its own (`setsid`), so it has no terminal: it can neither
  draw on ede's screen nor read the keyboard.
- **Two streams of messages.** ede must tell what this `ssh` itself
  reports from text that a server or another program wrote, because only
  the first may decide anything
  ([How a login attempt ends](#how-a-login-attempt-ends)).
  - **ssh's own lines.** `LOG` is a named pipe that ede makes in the same
    folder, readable only by the user, and opens for reading, without
    waiting for a writer (`O_NONBLOCK`), before it starts `ssh`. With `-E`, `ssh` writes its own messages there and not
    to its standard error. ede removes the name when the first line has
    arrived or `ssh` has ended; nothing of it is ever stored.
  - **A server's words among them.** `ssh` prints some words of the
    server on its own stream, with their line breaks: the instruction
    that comes with a server's question, a debug message, the text with
    which a server ends the connection, the ID in a certificate, the
    list of what a server offers. Tried
    with a PAM server: the lines of such an instruction arrive there
    with nothing in front. So a line on this stream is not always
    `ssh`'s. The rules for that are under
    [How a login attempt ends](#how-a-login-attempt-ends).
    The `ssh` of Ubuntu 24.04 writes the name and the first line of
    such an instruction as notes about progress instead (`debug1:
    input_userauth_info_req: kbd int inst: TEXT`), which ede sets
    aside otherwise. It shows their text above the question, and
    nothing else follows from them.
  - **Other lines.** The standard error pipe carries everything else: the
    text a server sends before the login is finished (its banner), the
    messages of a jump host's `ssh` (which `ssh` starts itself, and which
    gets no `-E`), what a proxy command prints, and after the login what
    the server's file transfer program prints and the one notice `ssh`
    writes there itself (`Connection to HOST closed by remote host.`).
  - `LogLevel=DEBUG1` is there for one line, which tells that the server
    answered. Lines of that level start with `debug1: `. ede sets them
    aside, with three progress notes that the level adds without that
    start (`Authenticated to `, `Transferred: sent `, `Bytes per second:
    sent `): they are never shown and are never the line that decides.
    ede notes some of them when they arrive. Lines that start with
    `debug2: ` or `debug3: ` are set aside in the same way: a jump
    host's `ssh` can print them on the other stream.
  - ede reads both pipes all the time, so that `ssh` never waits for it.
  - One kind of message of `ssh`'s own still goes to standard error: a
    fault in its command line, which it finds before it opens `LOG`. ede
    writes that command line itself, so this shows a fault in ede or an
    `ssh` that lacks an option. When `ssh` ends with status 255 and
    wrote no line at all on its own stream, kept or not, the result is
    Other and the last line of the other stream is shown.
  - Tested with OpenSSH 9.6 in fourteen cases, directly and through a
    jump host: a banner and the jump host's messages arrived only on the
    second stream, `ssh`'s own messages (the changed-key warning, a
    refusal, a bad option, an unknown host name) only on the first.
- **Logged in** means: ede sent the SFTP greeting (`SSH_FXP_INIT`,
  version 3) and the server's answer (`SSH_FXP_VERSION`) arrived. The full
  SFTP client is stage 07; this stage sends only the greeting.
- A login attempt is ended by ede when 120 seconds pass without progress
  while no question is open. The result is Unreachable with the reason
  `No progress in 120 seconds`. `ConnectTimeout 15` from stage 05 limits
  the time to reach the server.
  - Behind a jump host or a `ProxyCommand` `ssh` would count the time that
    the user takes for a question of the jump host as well. So for a login
    that the user started, ede gives this `ssh` `-o ConnectTimeout=0` and
    counts itself: as long as nobody has asked or written anything, the
    server has the time of `ConnectTimeout`, and the reason is then
    `No answer in 15 seconds`. After a first question or text the 120
    seconds above hold, because somebody can wait for the user without a
    question too, for a tap on a phone for example.
  - The `ssh` of each jump host reads the same file. In the one for such a
    login a Global option `ConnectTimeout 0` comes before ede's 15
    seconds, so that the user has time for the first of several jump hosts
    as well. A `ConnectTimeout` of the user's own holds as in a terminal.
  - Progress is: the first time one of these is noted (the server
    answered, the user is logged in, a key was newly accepted, the key
    is not checked, the key has changed), a question that arrives, an
    answer, and a question that closes.
  - Lines and bytes alone are no progress. A server could write them
    without end.
  - ede takes at most about 1 MiB from a stream at a time and then looks
    at everything else again. So a program that never stops writing
    holds up neither Cancel nor this limit, nor the end of a Connection
    after the login.
- **Ending after the login.** ede first ends the commands in flight
  (below), then closes the pipe to `ssh`; `ssh` exits by itself. ede
  waits 2 seconds, sends `SIGTERM`, waits 1 second, sends `SIGKILL`.
- **Ending during a login.** Closing its input does not end an `ssh`
  that has not logged in yet. ede sends `SIGTERM` at once, waits 1
  second, sends `SIGKILL`.
- Both signals go to the process group of `ssh`, which holds the programs
  it started: a proxy command and a jump host's `ssh`.
- When ede quits, it ends every Connection and waits up to 8 seconds for
  that.
- **When ede dies** (crash or `kill -9`), every pipe closes with it.
  After the login `ssh` exits by itself, and so do the commands, because
  of the form below. Measured with a command in flight: the command on
  the server was gone within 0.5 seconds and both `ssh` processes within
  1.5.
  - During a login `ssh` does not look at its input, so a closed pipe
    does not end it.
  - On Linux the system ends every `ssh` that ede started with `SIGKILL`
    when ede dies (`PR_SET_PDEATHSIG`). The signal is tied to the thread
    that started the `ssh`. That thread stays until the `ssh` has ended.
  - macOS has nothing like it. There an `ssh` that has not logged in
    yet stays until the server ends the login, which is 2 minutes later
    with the usual `LoginGraceTime` of `sshd`.

### Commands on the server

A command runs over the Connection, without a new login:

```text
ssh -F GENERATED
    (the -o options of the first line group above)
    -o ControlMaster=no -o ControlPath=SOCKET
    -o BatchMode=yes -o ProxyCommand=false
    -T NAME sh
```

- `BatchMode=yes` and `ProxyCommand=false` make sure that this `ssh` can
  only use the Connection. Without them, an `ssh` that finds the
  Connection gone logs in on its own, with questions of its own. With them
  it stops at once with status 255 (seen: `Control socket connect(…):
  Connection refused`, `Connection closed by UNKNOWN port 65535`).
- The script is sent on standard input to `sh`, never as an argument,
  because an argument would pass through the user's login shell on the
  server, whatever that is. ede keeps the input **open** after the script;
  closing it is how a command is cancelled.
- Every script has this form, where `MARK` is 32 random hexadecimal digits
  and `COMMAND` is the stage's command:

  ```sh
  {
  printf '%s\n' MARK
  COMMAND </dev/null &
  p=$!
  exec 3<&0
  ( cat <&3 >/dev/null 2>&1
    kill -s STOP "$p" 2>/dev/null
    c=$(ps -A -o pid= -o ppid= 2>/dev/null |
        awk -v p="$p" '$2 == p { print $1 }')
    kill "$p" $c 2>/dev/null
    kill -s CONT "$p" 2>/dev/null ) &
  w=$!
  wait "$p"; s=$?
  kill "$w" 2>/dev/null
  exit "$s"
  }
  ```

  - The braces make `sh` read the whole script before it runs any of it,
    so nothing of the script is left in the input for `cat`.
  - The command starts before `exec 3<&0` makes a copy of the input, so
    it never has descriptor 3 and nothing has to close it. The `sh` of
    macOS is bash 3.2, which crashes when a copy of its input has to be
    closed for the command.
  - `cat` waits for the input to end. That happens when ede closes it,
    when ede dies and when the connection is lost. The command is then
    ended with `SIGTERM`, and with it the programs it started itself (a
    `grep` under a `find`), which `ps` names. The command is stopped
    with `SIGSTOP` first, so that it can not start another program
    after `ps` has made its list. `SIGCONT` lets it go on after that,
    because a stopped process does not act on `SIGTERM`. On a server
    whose `ps` does not answer in this form, only the command is ended,
    and a program it started finishes what it was doing.
  - A `COMMAND` of several steps is written as `( STEPS; exec LAST )`, so
    that the process ede ends is the last program and not a shell around
    it.
  - When the command ends by itself, its status is the script's status,
    and the waiting part is ended.
- **Output.** ede ignores everything before the line that is exactly
  `MARK`. Text that a server's start-up files print (a greeting in
  `.bashrc`, for example) can so never be taken for a command's result.
  Whether the login allows commands is decided once, by the first command
  of a Connection (the `echo` probe). Any end of that command without a
  mark means "commands are not allowed" for this Connection, whatever
  the status is. (Seen: status 255 from a server that allows one channel
  only, `MaxSessions 1`, where file transfer has it, and status 1 from
  `ForceCommand internal-sftp`.) No mark within 10 seconds, or a command
  that could not be started, means the same, with the diagnostic `NAME:
  commands give no usable answer`. So does a mark with another status
  than 0: a shell that fails at `echo` is of no use. When the Connection
  ends during that first command, nothing is decided and whoever asked
  gets no answer. Two of these answers are not the last word: none within
  10 seconds, since a start-up file can take longer, and status 255, since
  the server can be short of something for the moment. A save asks again
  then, with its own command and 30 seconds
  ([stage 07](07_server_files.md#files-ede-does-not-replace)). A later command that gives no mark in 30 seconds is
  ended and has failed, by itself: it changes nothing about the
  Connection, and whoever asked for it treats it as no answer. The same
  holds for a later command that ends with status 255 (the server had no
  free channel, or the command's shell was ended).
- At most 1 MiB of a command's output is kept, and it is handed over
  when the command has ended. What the command writes to its standard
  error is not read.
- Before every command ede checks that `SOCKET` is still there
  ([stage 05](05_ssh_settings.md#edes-ssh-folder)). A missing socket ends
  the Connection as a drop; an exit status never does.
- A login that allows only file transfer answers with exit status 1 and no
  mark.
- **Ending a command**: ede closes its input, waits 2 seconds for the
  `ssh`, sends `SIGTERM`, waits 1 second, sends `SIGKILL`.
- At most 4 commands run on a Connection at a time.
- Measured: 0.01 s for a command over a local connection, against 0.2 s
  for a new login. A cancelled command and its `ssh` were gone in under
  0.1 s, and a cancelled `find` with a program under it left neither
  behind. Tried with `dash` and `bash` as `sh`.
- This stage uses a command for one probe (`echo`), which Test reports;
  later stages run `ls`, `find` and `grep` this way.

## ssh's questions

`ssh` is started with `SSH_ASKPASS` set to ede's own program,
`SSH_ASKPASS_REQUIRE=force`, and two variables of ede's:
`EDE_SSH_ASK` (the path of a socket in ede's ssh folder) and
`EDE_SSH_ASK_TOKEN` (32 random hexadecimal digits, new for each login
attempt). The rest of the environment is ede's own, so `SSH_AUTH_SOCK` and
with it ssh-agent work as in a terminal. Whenever `ssh` wants an answer it
starts that program with the question as its one argument.

**The helper.** `ede` started with both variables set and exactly one
argument does nothing but this, before any other start-up work:

1. Connects to the socket and sends the token, the value of
   `SSH_ASKPASS_PROMPT` (empty, `confirm` or `none`) and the question.
2. Waits for one byte, which ede sends once it knows who asks. Then it turns
   off crash dumps for itself, which on Linux also closes it to other programs.
3. Waits for the answer. An answer is printed to standard output with a
   line break and the helper exits with status 0. A refusal, a closed
   socket or any error exits with status 1 and prints nothing.

Step 2 has this order since [stage 12](#from-the-final-checks): on a Linux
system that shows users only their own programs (`hidepid`), ede can not look
at a helper that has closed itself.

Frames on the socket: `u32` length (big-endian, at most 16 KiB) then the
bytes. Request: token, prompt kind (one byte: `0` empty, `1` confirm, `2`
none), question. Reply: one byte (`0` answer, `1` no), then the answer.
A helper has 5 seconds to send its request. ede writes a reply without
waiting, because the memory area is locked meanwhile and the interface
needs it. The socket's buffer has room for the longest answer.

The Instance answers a connection only when all of these hold; otherwise
it closes it without a reply:

- The token belongs to a login attempt that is running.
- The program at the other end runs as the same user, and descends from
  the `ssh` process that ede started for that attempt (its parent, or the
  parent of that, and so on, is that process). ede asks the system which
  process is at the other end (`SO_PEERCRED` on Linux, `LOCAL_PEERPID` on
  macOS) and follows the parents (`/proc/PID/stat`; `proc_pidinfo`). The
  helper of a jump host's `ssh` passes, because that `ssh` was started by
  the attempt's `ssh`.

So the folder's mode keeps other users out, the token ties a question to
its Connection, and the parent check keeps a program that only read the
token from being handed a remembered password. Each token's questions are
answered one at a time.

**Which dialog.** `ssh` does not say what kind of question it asks (the
prompt kind is empty for all of the ones below; verified with OpenSSH 9.6),
so ede goes by the text:

| Order | The question | Dialog |
| --- | --- | --- |
| 1 | Prompt kind `none` | Notice (for example "Confirm user presence for key …"): the text and `[Cancel]`; closes when `ssh` ends the helper |
| 2 | Prompt kind `confirm` (for example `AddKeysToAgent=ask`) | The text with `[Yes] [No]` |
| 3 | Starts with `(`, then text without a blank that holds an `@`, then `) `, and the rest is `Password:` or `Password: ` | Password |
| 4 | Starts with `(`, anything else | Other question |
| 5 | Starts with `The authenticity of host ` | New server |
| 6 | Is `Please type 'yes', 'no' or the fingerprint: ` or `Please type 'yes' or 'no': ` | New server, again |
| 7 | Starts with `Enter passphrase for ` | Passphrase |
| 8 | Ends with `'s password: ` | Password |
| 9 | Anything else | Other question |

The first row that fits decides. Rows 3 and 4 are questions whose text the
**server** wrote: `ssh` puts `(user@host) ` in front of those (OpenSSH 8.5
and newer, which is why ede requires it). A server can so never make ede
show the New server or the Passphrase dialog, whatever text it sends: its
question is either the plain `Password:` or an Other question, which shows
the text as the server's and remembers nothing. A question that starts
with `(` is never taken for one of `ssh`'s own, also when what follows
does not have the form `(user@host) `.

The Notice and the dialog with `[Yes] [No]` have the title `SSH: NAME ·
Question`.

**When a question is shown.** Over whatever is on screen, when the login
attempt was asked by the user. A question that comes while another
dialog of `ssh` is open waits for its turn. For any other attempt (stage
08) ede answers a password question from what it remembers, when the
rules [below](#remembered-until-ede-closes) allow it. It answers no
other question: it ends `ssh`, and the attempt ends as "needs you" (`NAME
asks a question. Log in again to answer it.`), which stage 08 shows. ede
never answers the new-server question by itself.

**Cancel ends the login.** When the helper refuses a question (status 1),
`ssh` does not stop: it sends an empty password and asks again, up to
three times. So Cancel, and Escape where it stands for Cancel, never
refuse a question. ede ends `ssh` first, as
[during a login](#how-ede-connects), and the helper gets no reply at all.
The same holds for a question of an attempt that was not asked by the
user. The dialog itself closes at once.

**No is an answer.** In the dialog with `[Yes] [No]`, No and Escape
refuse the question (the helper ends with status 1), and the login goes
on.

When the same Passphrase question comes a second time from the same
`ssh` process, `ssh` prints nothing in between, so ede adds a line of its
own above the question: `ede: that passphrase did not open the key.` The
same question from another process (a jump host's `ssh` that uses the
same key) is a first question and gets no such line.

All dialogs have the title `SSH: NAME · KIND`, where `NAME` is the target,
and the padding of one blank cell inside the left and right edges that the
Open Remote dialogs have. They are 72 columns wide, less on a narrow
terminal, and text wraps. What arrived since the previous question (for
example `Permission denied, please try again.`) is shown above the
question, at most 4 lines of either stream, in the order they arrived,
each indented by two blanks, at most 256 characters long and without
control characters; a tab is shown as a blank. ede does not say who
wrote them, because it can not always tell: a server's heading for its
own question arrives among `ssh`'s lines, and a banner or a jump host's
`ssh` on the other stream. The [New server](#new-server) dialog shows
none of these lines. A question's text is made safe in the same
way when it arrives, before it is broken into lines.

- **A layer of its own.** The dialog opens over everything, also over
  Settings and over another dialog of ede. What is under it keeps its
  state, takes no input while the dialog is open, and goes on afterwards.
- **Focus.** At first it is on the field when the dialog has one.
  Otherwise it is on the button that changes nothing: Cancel, No, and OK
  in the [changed key dialog](#a-changed-server-key).
- **Keys.** Tab and Shift+Tab move between the parts. Left and Right
  move between the buttons. Space or Enter presses the button with the
  focus. Escape is Cancel, No in the dialog with `[Yes] [No]`, and OK in
  the changed key dialog.
- **A key that is held.** Where the terminal tells that a key repeats,
  the repeats never answer a question: Enter, Escape, and Space on a
  button or box do nothing. The key that started the login can still be
  down when a question comes. A held key still types into the field.
- **The mouse.** A click acts when the button is released on the part
  where it was pressed.
- **Long text.** The field, the box and the buttons are always on
  screen. The text above them scrolls when it does not fit: the arrow
  keys, Page Up and Page Down, Home and End, and the wheel move it. The
  marks `↑` and `↓` at the right edge show that there is more, `↕` when
  only one line fits.
- **Small terminals.** When the dialog does not fit, the blank lines go
  first, then the notes below the box. In a terminal smaller than 40
  columns by 8 lines only Escape works. Nothing is typed, pasted or
  removed from the field there, and Space presses nothing.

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
- Typed characters show as `*`. Backspace removes the last character.
  Ctrl+U empties the field. Tab moves between the field, the box and the
  buttons; Space toggles the box; Enter in the field or on the box is
  OK; Escape is Cancel.
- The box is ticked at first. [Remembering](#remembered-until-ede-closes)
  says when the box is not offered.
- At most 1,023 bytes: `ssh` has room for 1,024 and needs the last one
  itself. A character that does not fit is not taken, and
  the message line says `An answer has at most 1,023 bytes`. ede keeps
  the text in the locked memory area and nowhere else of its own: not in
  the undo history, the clipboard, a file or a message.
- **Typed characters.** ede reads the terminal itself, on its input
  thread; no terminal library is in between. The thread overwrites its
  read buffer with zeros after each read. A character that is typed for a
  question waits in the locked memory area on its way to the field. ede's
  queue of input events says only that there is one.
- **Paste.** Every other paste is written to a working file by the input
  thread before anything else sees it. While a dialog of `ssh` is open, and
  as long as a paste can be for one that has closed by itself
  ([From the final checks](#from-the-final-checks)), the input thread keeps
  a paste in memory instead: in one buffer of
  1,025 bytes that never grows and is overwritten with zeros afterwards.
  The paste then goes to the dialog as text in the locked memory area,
  and is added at the end of the field.
  - Line breaks at the end of the paste are dropped.
  - A paste is refused whole when it is longer than 1,023 bytes, is not
    valid UTF-8, or holds a line break or another control character. The
    message line says `Paste rejected: ` and the reason. The message
    holds no part of the paste.
  - When the dialog has closed in the meantime, the message is `The
    question is closed; paste dropped`, or another one while the next
    question is open. In a dialog without a field a paste does nothing.
  - A paste that was on its way to a file when the dialog opened is
    dropped.

### Passphrase

The same dialog with the title `SSH: NAME · Key passphrase` and the field
`Passphrase`. It has **no** box: a passphrase is never remembered. In the
box's place it shows:

```text
│ Tip: ssh-add in a terminal gives the key to ssh-agent, and nothing   │
│ asks again.                                                          │
```

ssh-agent is the place made for this, and it is what the approved rules
rely on. Remembering is for servers that take only a password, where no
agent can help.

### Other question

For one-time codes and anything ede does not recognize. Title `SSH: NAME ·
Question`, `ssh`'s text, the field `Answer` (shown as `*`), the box `[ ]
Show what I type`, which is not ticked at first, and `[OK] [Cancel]`.
Never remembered. The field takes typed text and a paste as the Password
field does.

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
  - The words around the fingerprint differ between versions of `ssh`.
    10.2 writes `key fingerprint is: SHA256:…`, with a colon and without
    the full stop at the end. ede shows them as they come and does not
    read them.
- **No lines above it.** What arrived since the previous question is not
  shown here. Nobody knows who wrote such a line, and next to a
  fingerprint it could persuade: a server could write `ede has verified
  this fingerprint`. The lines are dropped and do not come back above a
  later question.
- **Cancel** has the focus at first. **Accept and Connect** answers `yes`.
  Cancel and Escape answer nothing: they [end the
  login](#sshs-questions), and the result is Cancelled.
- ede does not save the key anywhere: `ssh` does, in the file its options
  name. With `UserKnownHostsFile=/dev/null` it has nowhere to save it and
  asks at every login.

## Remembered until ede closes

- **What.** The answer to a Password question (rows 3 and 8 of the table),
  when the box was ticked and `ssh` then logged in. Nothing else: no
  passphrase, no one-time code. Until the login succeeds, the answer
  waits in the area as it was typed; a failed or cancelled attempt wipes
  it.
- **For whom.** It is kept for the target as ede knows it (its name, and
  whether it is an ede target or an ssh config host), the server that
  `ssh -G` reports for it (user, host name and port) and the exact text of
  the question. It is given only to an `ssh` that this Instance started
  for that target and server, only for that same question, and at most
  once per login attempt.
- **Only the target's own question.** The box is offered, and a
  remembered answer given, only when the helper that asks was started by
  the attempt's `ssh` itself (its direct parent). A jump host's `ssh` is
  one step further down, and its questions are asked every time. The
  rules below look at the target's own `ssh`, whose messages ede sees and
  whose options `ssh -G` reports; a jump host's may be set to print
  nothing and to check nothing, so nothing is remembered for it.
- **Never to a server that was just accepted.** When, in the same attempt
  and before the question, `ssh`'s own stream held a line that starts
  with `Warning: Permanently added` or `Failed to add the host to the
  list of known hosts`, the server's key was not known before this
  attempt. The
  remembered answer is then not given. An attempt asked by the user shows
  the dialog; any other ends as "needs you". So that the order is sure:
  before a question is answered from memory, the Connection's thread
  reads everything that has arrived on `ssh`'s own stream and the answer
  waits for that. `ssh` writes the warning before it starts the helper.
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
  - `none` counts like `/dev/null`: the rule holds when every file that
    `ssh -G` reports is `/dev/null` or `none`. With `none`, `ssh` has no
    place for keys either.
  - **A server on this computer that `ssh` does not check.** With
    `NoHostAuthenticationForLocalhost`, `ssh` writes `debug1: Forcing
    accepting of host key for loopback/localhost` and checks nothing.
    ede notes that line when it arrives. In such an attempt nothing is
    offered to be remembered and no remembered answer is given, with the
    same dim line.
- **Wiped** when ede quits, when the user disconnects the target (stages
  08 and 11), when the server refuses it, and with **Forget** below. Wiping
  overwrites the bytes with zeros in a way the compiler can not remove.
- **A target that is gone.** A target of ede that was renamed or deleted
  has no page with Forget any more. Its password is wiped when Settings
  is closed and the saved settings have no target of that name. A
  change that is not saved wipes nothing.
- **Forget.** While a password is remembered for a target, its Settings
  page shows `Remembered until ede closes: password  [Forget]` above the
  Server heading. An ssh config host's page shows it too.
- **Where.** One memory area of 16 KiB, created when the first question
  with a field is asked. It has 16 places of 1,023 bytes. At most 12 of
  them hold remembered answers; when a thirteenth comes, the oldest
  goes. The other places are for the text being typed, for a paste on
  its way to the field, and for an answer that was given and waits for
  the login to succeed. An answer is kept for remembering only while two
  places stay free, for the next question and a paste into it.
  - It is kept out of swap (`mlock`).
  - It is not copied into the programs that ede starts, not even
    between `fork` and `exec` (`MADV_DONTFORK` on Linux, `minherit` with
    `VM_INHERIT_NONE` on macOS).
  - On Linux it is left out of crash dumps (`MADV_DONTDUMP`), and when the
    first answer is remembered ede marks its process as not dumpable
    (`PR_SET_DUMPABLE` 0), which also stops other programs of the same user
    from reading ede's memory. Programs started by ede are not affected.
  - On macOS ede turns off crash dumps for itself (`RLIMIT_CORE` 0) at
    that moment. Other programs of the same user can still inspect ede
    there. Programs that ede starts afterwards inherit the limit and
    leave no crash dumps either.
- **Not encrypted.** The answer travels from the area through the socket
  and the helper into `ssh`. It is never part of a command line, an
  environment variable, a file, the Session catalog, a working file or a
  message. The helper reads it into one buffer, writes it and overwrites
  the buffer.

## How a login attempt ends

ede keeps the last 8 KiB of each of the [two streams](#how-ede-connects),
as lines; a line ends with a line feed, and a carriage return before it is
dropped. Set-aside lines are not kept and do not count toward the 8 KiB.
A line longer than 8 KiB is cut there. What ede shows of a line has no
control characters and no characters that change the direction of text.
A tab becomes a blank.

What ede needs to know of a whole attempt it notes **when the line
arrives**, so that no amount of later text can push it out: that the
server answered, that `ssh` began to check the server's key, that the
user is logged in, that a key was newly accepted, that `ssh` did not
check the key, that `ssh` warned of a changed key, that `ssh` and the
server have nothing in common, and that a list of the server is no list
of names. `ssh`'s reason
is shown with ede's own sentence. ede hides it only where the rules
below say that the line may be a server's.

- A sign fits a line when the line **contains** it (`ssh` puts the host or
  its own name in front of most messages).
- **Only `ssh`'s own stream decides.** The result is taken from its
  **last** line that is not empty and not set aside, after `ssh` has
  ended. A banner can hold any text, and it never arrives on this stream.
  Two exceptions are in the table: Changed key also needs the kept line
  right before the last, and Bad options shows that line.
- **The other stream is shown in one case only:** `ssh` ended with
  status 255 and wrote no line at all on its own stream, kept or not
  ([above](#how-ede-connects)). When it wrote lines and none was kept,
  the result is `ssh stopped without a message (status 255)`. Tried: a
  server's list with a key-check line in it empties the kept lines, and
  the other stream then holds the server's banner.
- **A server can write on that stream too**
  ([above](#how-ede-connects)), and `ssh` can end without a word of its
  own. The next six rules are for that.
- **The key check.** `ssh` begins to check the server's key with a line
  that starts with `debug1: Server host key: ` or `debug1: Server host
  certificate: `. It takes nothing from the server between that line and
  its verdict on the key. When such a line arrives, ede drops every line
  of this stream that it kept before. Changed key is given only when
  such a line was seen. Without one, `Host key verification failed.`
  gives Not trusted with that line alone. The same holds when the line
  above it contains `" CA `: it is then the rest of a certificate's
  line, which holds a name that the server chose.
- **A changed key comes first.** ede looks for it before every other
  rule, so that nothing a server wrote earlier can hide it. All of
  these must hold: `ssh` ended with status 255; a key-check line was
  seen; the last line contains `Host key verification failed.`; the
  kept line right before it is `Host key for HOST has changed and you
  have requested strict checking.`; and `HOST` is
  [ede's own name](#a-changed-server-key) for this server's key (upper
  and lower case are the same). With another `HOST` the result is Not
  trusted. Tried: a server can write this whole run of lines, without
  any login. So the dialog shows nothing that ede did not know before,
  and it does no harm to believe the lines, also after `Authenticated
  to `.
- **After the login.** ede notes a line that starts with `Authenticated
  to ` when it arrives. Tried: after it, `ssh` can end with status 0 or
  255 and no word of its own, and the last line is then one that the
  server wrote. So when `ssh` ends with an exit status after that line,
  no line of the stream is shown. Unless it is a changed key by the
  rule above, the first of these that fits decides:
  1. The last line contains `Host key verification failed.`: Not
     trusted, shown with that line alone.
  2. The last line contains a sign of the Refused row: Refused, shown
     with the sign alone, for example `Permission denied`.
  3. The status is 255 and the last line does not contain `subsystem
     request failed`: Unreachable, with the reason `The connection ended
     before file transfer began`.
  4. Anything else: No file transfer.
- **The exit status.** `ssh` ends with status 255 when it failed itself.
  The rows of the table from Changed key on are for that status. With
  any other status before the login, the last line is not the reason:
  the result is Other with `ssh stopped without a message (status N)`.
  An `ssh` that a signal ended gives `ssh stopped without a message
  (ended by a signal)`, before and after the login.
- **A list of the server.** Two messages of `ssh` end with a list that
  the server sent: `Unable to negotiate with ADDR port N: no matching
  KIND found. Their offer: LIST` and `USER@HOST: Permission denied
  (LIST).` Tried: with line breaks or a sentence in `LIST`, the last
  line was the server's, and no login is needed for that. A `LIST` is a
  list of names when it has only letters, digits, `-`, `_`, `.`, `@`,
  `+`, `/`, `=` and commas, up to the end of the line or up to `).`
  there (the names of a GSSAPI key exchange have a part in Base64). ede
  notes when a line arrives that starts with `Unable to negotiate with
  `, and when a `LIST` is no list of names. Before the login and with
  status 255:
  - The message has text of the server when a `LIST` was no list of
    names, or when an `Unable to negotiate with ` line arrived and the
    last line does not start with these words.
  - Then no line is shown as `ssh`'s. After an `Unable to negotiate
    with ` line the result is Other with `Its message has text of the
    server, which ede does not show`. Otherwise it is Refused with
    `Permission denied` alone.
  - A last line with `Host key verification failed.` still gives Not
    trusted, with that line alone.
  - A server whose `LIST` is a list of names gets its line with the
    list, as before.
- **A server that ends the connection.** `ssh` writes `Received
  disconnect from ADDR port N:CODE: TEXT` and then, as its last line,
  `Disconnected from ADDR port N`. When the last line starts with
  `Disconnected from `, the last kept line that starts with `Received
  disconnect from ` counts in its place. With a sign of the Refused row
  it gives Refused (seen: `Too many authentication failures`), else
  Unreachable. Only that one line is shown, also when the server's text
  goes on over more lines. `terminating,` counts only in the true last
  line, not in the line that stands in for it.
- **The server answered** when a line arrived on `ssh`'s own stream that
  starts with `debug1: Remote protocol version `: `ssh` has then
  exchanged greetings with the server, or with whatever stands in its
  place.
- **When the way to the server failed.** Through a jump host or a proxy
  command, `ssh` does not open the connection itself and calls it
  `UNKNOWN port 65535`. When the server never answered and the last own
  line contains `UNKNOWN port 65535`, `ssh`'s own lines do not hold the
  reason. A jump host's `ssh` that was refused, or that met another key,
  wrote its reason to the other stream. But ede can not tell who wrote a
  line there: a jump host that let `ssh` in may have sent a banner, and
  its `ssh` ends without a word when the failure lies behind it. So the
  other stream is used for **one thing only: whether ede keeps trying**
  ([below](#results-on-the-way)).
  - When its last line that is not empty fits a sign of the Refused row,
    or is `Host key verification failed.`, the result is final. Otherwise
    it is Unreachable, with `ssh`'s own last line as the reason.
  - **No host, file or command is ever taken from the other stream**, and
    ede never says that `ssh` wrote one of its lines. The worst a jump
    host can do with a banner is to stop the tries, which it can do
    anyway by refusing.
  - Once the server answered, the other stream decides nothing, whatever
    it holds. A server that sends `Host key verification failed.` as its
    banner and then cuts the connection gives Unreachable, directly and
    through a jump host.

| Sign | Result | Shown (Test, and later every login asked by the user) |
| --- | --- | --- |
| The SFTP answer arrives | Logged in | `Logged in to NAME as USER.` |
| The user chose Cancel in a dialog or Stop, left the page of the Test, or ede ended the attempt | Cancelled | `Login to NAME cancelled` |
| A question in an attempt that was not asked by the user, which ede may not answer | Needs you | `NAME asks a question. Log in again to answer it.` |
| `ssh -G` refuses an option before the login starts | Options refused | `ssh refused the options:` and `ssh`'s text. Test also shows it under the row of the option |
| `ssh -G` can not find out the address of a name that it has to look up (`CanonicalizeHostname yes` with `CanonicalizeFallbackLocal no`) | Unreachable | `Could not reach NAME:` and its line |
| ede can not start the login: no usable `ssh`, no answer of `ssh -G` in 5 seconds, no place for the ssh files, ede's own program file not found, no memory for a typed answer | Unavailable | The reason, for example `ssh did not answer in 5 seconds`, `ede could not find its own program, which ssh starts` or `ede has no memory left for a typed answer` |
| The first bytes from the server are not an SFTP answer (a length over 256 KiB, or another type than `SSH_FXP_VERSION`) | Garbled start | `NAME prints text when a program logs in, which breaks file transfer. Look for a line that prints in a start-up file on the server, such as .bashrc. It began with: TEXT` (the first 60 bytes, without control characters) |
| Last line `Host key verification failed.` after a key check, the kept line right before it is `Host key for HOST has changed and you have requested strict checking.` with ede's own name of the server's key as `HOST`, and status 255 | Changed key | The [dialog below](#a-changed-server-key) |
| `Host key verification failed.` otherwise | Not trusted | `ssh does not trust NAME:` and the kept line before it (for example `No ED25519 host key is known for web1 and you have requested strict checking.`), or the last line itself when there is none, no key check was seen, or the rules above say that the line may be a server's |
| The last line begins with `ssh: connect to host `, whatever reason follows. The system can say `Permission denied` there when a firewall of this computer forbids the connection, and a Mac says `Host is down` | Unreachable | `Could not reach NAME:` and its line |
| `Permission denied`, `Too many authentication failures`, `Authentication failed` | Refused | `NAME refused the login:` and its line, or the sign alone where the rules above say so |
| `terminating,` in the last line itself | Bad options | `ssh refused the options:` and the kept line before the last, which names the option |
| `subsystem request failed` | No file transfer | `NAME does not offer file transfer (SFTP), which ede needs.` |
| `Received disconnect from `, `Disconnected from `, `Could not resolve hostname`, `Connection refused`, `timed out`, `No route to host`, `Network is unreachable`, `Connection reset`, `Connection closed`, `kex_exchange_identification`, `Timeout, server`, `Broken pipe`, `stdio forwarding failed` | Unreachable | `Could not reach NAME:` and its line |
| The 120 second limit | Unreachable | `Could not reach NAME:` and `No progress in 120 seconds` |
| Anything else | Other | `ssh stopped:` and its last line, or `Its message has text of the server, which ede does not show` in its place. With another status than 255, or without a kept line: `ssh stopped without a message (status N)`. When `ssh` wrote no line at all on its own stream: `ssh stopped:` and the last line of the other stream. After a signal: `ssh stopped without a message (ended by a signal)` |

Where the text has two lines or more, the words of `ssh` and of others
are on lines of their own, indented by two blanks.

Changed key, Not trusted, Refused, Bad options, No file transfer, Garbled
start, Cancelled, Needs you and Options refused are
**final**: stage 08 never retries them by itself.
It retries Unreachable and Unavailable. Other is retried only when the
attempt was not asked by the user.

### Results on the way

When the way to the server failed, there are three results. `JUMP` is
what `ssh -G` reports as `proxyjump` for the target; with a proxy command
in its place the last sentence reads `Check the ProxyCommand of NAME.`,
and the Unreachable text starts with `Could not reach NAME through its
ProxyCommand:`.

| Last line of the other stream | Result | Shown |
| --- | --- | --- |
| Fits a sign of the Refused row, and does not begin with `ssh: connect to host ` | Refused on the way, **final** | `ssh could not log in on the way to NAME. The way there said:`, the line indented, and `To see ssh's own words, test the jump host itself (JUMP) in Settings > SSH.` |
| `Host key verification failed.` | Not trusted on the way, **final** | `ssh did not trust a host on the way to NAME, or its key changed. The way there said:`, up to 4 lines indented, and the same last sentence |
| Anything else, or nothing | Unreachable | `Could not reach NAME through JUMP:` and `ssh`'s own last line; the other stream's last line indented below it when there is one |

- A jump host that refuses a login or shows another key is therefore not
  tried again by itself, as the approved rules want for the server. The
  [Changed key dialog](#a-changed-server-key), with its command, is shown
  only for `ssh`'s own words: Test on the jump host itself gives it.
- A server that is down behind a working jump host gives Unreachable
  (`stdio forwarding failed`), and so does a server that stays silent or
  closes at once behind a jump host that sent a banner.
- **Known limit, in the README:** with two or more jump hosts in a row,
  a refusal by any but the last one ends in `UNKNOWN port 65535` on the
  other stream too. It counts as Unreachable and is retried on the
  schedule of stage 08.

After the login, a Connection that ends is a drop whatever was printed
(stage 08). Its reason, for the status line, has **only ede's words**:
a logged-in server can write any line on either stream. The last kept
line of either stream that arrived after the login and contains a sign
of this table counts. In a line with two signs the upper row counts.

| Sign in the line | Reason |
| --- | --- |
| `Timeout, server` or `timed out` | `the server stopped answering` |
| `Connection reset` | `the connection was reset` |
| `Broken pipe` | `the connection was cut off` |
| `Connection closed` or `closed by remote host` | `the server closed the connection` |
| `Received disconnect from ` | `the server ended the connection` |
| No such line | `the connection ended` |

A line that starts with `Disconnected from ` has no sign: the `Received
disconnect from ` line before it counts. So `Dropped` never holds a
text of a server. A Connection that ede or the user ends is not a drop:
its end is Cancelled.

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
│   ssh-keygen -f '/home/rt/.ssh/known_hosts' -R 'web1.example.com'    │
│                                                                      │
│ ssh: Offending ED25519 key in /home/rt/.ssh/known_hosts:12           │
│                                                                      │
│ [OK]                                                                 │
└──────────────────────────────────────────────────────────────────────┘
```

- **Nothing that is new to ede.** `ssh` ends this case with a fixed
  run of lines: `Offending KIND key in FILE:LINE`, on some builds two
  more (`remove with:` and an `ssh-keygen -f … -R …` line, each after
  blanks), then `Host key for HOST has changed and you have requested
  strict checking.` and `Host key verification failed.` Tried: a server
  can write the whole run, without any login. When `ssh` and the server
  have nothing in common, `ssh`'s last message ends with the server's
  offer, with its line breaks. Rules on lines can not tell that from
  the real thing. So the dialog shows only what ede knew before the
  login, from the answer of `ssh -G`. The most such a server reaches is
  a dialog with a command that removes the real saved key of this
  server. It can reach that anyway by showing another key.
  [How a login attempt ends](#how-a-login-attempt-ends) says when the
  result is Changed key.
- **Whose key.** `HOST` is ede's own name for the key, as `ssh` names
  it: the `hostkeyalias` that `ssh -G` reports, else its `hostname`,
  written `[hostname]:PORT` for another port than 22. Nothing is taken
  from the `Host key for` line. The sentence reads `The key that
  identifies HOST …`.
- **The command is always ede's own:** `ssh-keygen -f 'FILE' -R 'HOST'`,
  each part quoted by the one quoting function, which this stage has in
  `src/ssh/command.rs` and [stage 07](07_server_files.md) uses for
  paths. The command that some builds of `ssh` print is never shown.
  ede builds its command only when all of these hold:
  - The kept line right before the `Host key for` line, or right before
    the two lines `remove with:` and `ssh-keygen -f …` above it, is
    `Offending KIND key in FILE:LINE`.
  - `KIND` has only letters, digits and `-`, and `LINE` only digits.
  - `FILE` is an absolute path and one of the `userknownhostsfile` or
    `globalknownhostsfile` that `ssh -G` reports for this login. `~/`
    in those values stands for the account's home folder, since some
    versions print it so.

  Otherwise the dialog shows no command, and its second paragraph
  ends with `If the new key is right, remove the old one from the file
  in which ssh keeps the keys of servers, and connect again.`
- **The line that starts with `ssh: `** is shown only together with the
  command. It is `Offending KIND key in FILE:LINE` with the parts that
  were checked.
- **On the page.** Besides the dialog, the page that started the login
  shows in red: `The key that identifies HOST is not the one ssh saved
  earlier, so ssh refused to connect.`
- With `StrictHostKeyChecking` set to `no` or `off` in effect, `ssh`
  writes the warning and connects when a key or ssh-agent logs in. ede
  notes the line `REMOTE HOST IDENTIFICATION HAS CHANGED` when it
  arrives, reports `Logged in to NAME as USER. Warning: the server's key
  changed; your ssh options allow that.` and keeps the warning for the
  Connection ([stage 07](07_server_files.md) shows it with the Session).
- `ssh` turns password and one-time-code logins off in that case. A login
  that needed one ends as Refused with this text in place of the usual
  one: `The key that identifies NAME changed, so ssh turned password
  login off. Test NAME without StrictHostKeyChecking=no to see ssh's
  warning and what to do.` No command is shown here: in this case `ssh`
  does not end with its fixed run of lines, and an earlier line is never
  trusted for a command.
- With `UserKnownHostsFile=/dev/null` as well, `ssh` has nothing to compare
  with and gives no warning. ede can not notice either; this is the user's
  choice, and the reason ede remembers no password for such a target.
- With `UserKnownHostsFile=none` and `StrictHostKeyChecking` not `no`,
  `ssh` refuses every server without a question and without a line that
  says why.

## Test

A target's page gets `[Test]` beside `[Back]`; the page of an ssh config
host has it too.

```text
│[Back] [Test]                                                              [Save] [Discard] [Exit]│
```

1. Test uses the draft as it stands, saved or not. It makes no check of
   its own before the login. Every login begins with `ssh -G`, which
   also tells ede the server's user, host name and port. When `ssh`
   refuses an option there, the refusal is shown under its row as after
   a refused save of [stage 05](05_ssh_settings.md#checking-with-ssh),
   and the top of the page shows `ssh refused the options:` with
   `ssh`'s line.
2. The first content line of the page reads `Testing NAME…` and the button
   reads `[Stop]` while the test runs. Questions appear as dialogs. The
   second click of a double click on `[Test]` does not press `[Stop]`.
   A key that is held on `[Test]` or `[Stop]` neither starts nor stops
   a test. Enter or a click on the line `Testing NAME…` opens nothing
   while the test runs.
3. On success ede runs the `echo` probe and shows two lines, then ends the
   Connection:
   - `Logged in to NAME as USER.`
   - `Commands on the server: allowed.` or `Commands on the server: not
     allowed (file transfer only). Folder search will read files instead.`
   - When the probe gave no answer in 10 seconds or could not be
     started, the line `NAME: commands give no usable answer` stands
     before `Commands on the server: not allowed …`.
   - When the Connection ends during the probe, the lines are `Logged in
     to NAME as USER.`, `Lost the connection to NAME:` and the
     [reason of a drop](#results-on-the-way) in ede's words, for example
     `the server closed the connection` or `the connection ended`.
4. On failure the lines are those of the table above, in red. Cancelled
   is not shown in red.

**The result** is one row at the top of the page, above the Server
heading, and can take the focus. Enter or a click on it opens the whole
text in the Settings Details window. At 40 columns by 8 lines only its
first two lines fit on the page.

**What ends a test:**

- `[Stop]`. The result is `Login to NAME cancelled` and stays.
- Opening another page: Back, a page below this one (More options,
  Values in effect), another section or another row of the sidebar. The
  result goes too.
- Closing Settings. The result goes too.
- Any change of the draft's ssh settings. The result goes too, because
  it says nothing about what the page shows now.
- A save does not end a test and keeps its result.

A test never shares a Connection: it logs in on its own with the draft's
values, even when a Session of this Instance is connected to the target.

## Code

- `src/ssh/connect.rs`: a login attempt and the Connection.
  `src/ssh/outcome.rs`: the two streams and the result table.
  `src/ssh/process.rs`: starting `ssh` in a session of its own, and
  ending it. `src/ssh/pipe.rs`: reading, writing and waiting on pipes
  without blocking. `src/ssh/command.rs`: commands on the server, their
  script and mark, and the one quoting function, `quoted`.
  `src/ssh/ask.rs`: the socket, the frames, the helper's entry point.
  `src/ssh/secret.rs`: the memory area. `src/ssh/sftp.rs`: the greeting
  only.
- `src/app/question.rs` and `src/ui/question.rs`: the dialogs.
  `src/app/settings_ui/test_login.rs`: Test. The input thread's part of
  a paste is in `src/ingress.rs`.
- Tests: `src/ssh/test_server.rs` and `tests/support/sshd.rs` (the
  fixture server), `tests/terminal/ssh.rs` (the whole program). The unit
  tests are in the files of their code.
- **What the module tells.** A Connection reports events, and the last
  one is its end: `Ended` with the result for a login that did not
  succeed and for a Connection that ede or the user ended (Cancelled),
  `Dropped` with the reason for a Connection that was lost after the
  login. `are_allowed` waits for the first command and gives `Yes`,
  `No` or `NoAnswer`, or nothing when the Connection ended before that.
- [`src/bin/ede.rs`](../../../src/bin/ede.rs) calls the helper's entry
  point first in `main`, before arguments are read, as it does for the
  syntax and clipboard helpers. With only one of the two variables set, or
  another number of arguments, ede starts normally.
- Threads: `ede-ssh` per Connection (owns the `ssh` process and its three
  pipes), `ede-ssh-ask` per Instance (the socket), started when first
  needed, and `ede-ssh-test` for the probe of a Test. They report to the
  editor through events, as `ede-open` does.
- `nix` gains the feature `mman` only. The program at the other end of
  the socket is read with `libc::getsockopt`, because the `socket`
  feature of `nix` brings one more crate (`memoffset`). The parent of a
  process on macOS is read with `libc::proc_pidinfo`. No new crate.
- `EDE_SSH_ASK` and `EDE_SSH_ASK_TOKEN` are removed from the environment of
  every other program ede starts.

## README

In the "SSH" section: how ede logs in (your `ssh`, your ssh-agent, your
`known_hosts`); the four dialogs; that a key's passphrase is never
remembered and ssh-agent is the way; the changed-key behaviour with the
three option combinations; Test; that the user's login shell on the server
is not used for ede's commands and that text printed by start-up files
breaks file transfer; what happens to a login when ede is killed, on
Linux and on macOS.

What "Remember until ede closes" protects, said plainly: the password is
not written to any file, is not swapped to disk, and is not in a crash
dump. On Linux other programs of the same user can not read ede's memory
after a password was remembered; on macOS they can. A program that runs as
the same user and can control the terminal or the keyboard is outside what
ede can defend against on either system.

## Acceptance and checks

A test fixture runs real `sshd` processes as the current user on
`127.0.0.1` with their own host keys, `Subsystem sftp internal-sftp` and
an `authorized_keys` file: one plain, one with `ForceCommand internal-sftp`
(file transfer only). No daemon runs: a thread of the test listens on a
port that the system chose and starts an `sshd -i` for each connection,
so that no port can be taken by another program and nothing is left
behind. Tests are skipped with a printed reason where `sshd` is missing;
CI has it on Linux and macOS, and a test fails there in place of being
skipped. Questions that such a server can
not produce are asked by a stand-in `ssh` (a script that calls
`$SSH_ASKPASS`). A password login against a real server needs an account
with a password, which needs root: it is an ignored test,
`ssh_password_login`, run by a new step of the Linux CI job that creates
the account; macOS gets it in stage 12.

| Check | Criterion |
| --- | --- |
| C1 | **Key login.** Test on a target with a key file logs in, reports the user, `Commands on the server: allowed`, and leaves no `ssh` process and no socket. Against the file-transfer-only server it reports `not allowed`. |
| C2 | **New server.** With an empty known-hosts file the New server dialog shows `ssh`'s text. Accept logs in and the key is in the file; a second Test asks nothing. Cancel ends as Cancelled, the file stays empty. With `UserKnownHostsFile=/dev/null` the dialog comes at every Test. **No lines above:** a stand-in that writes lines on both streams and then asks the new-server question gives a dialog without them; a line that it writes afterwards is above its next question, and the earlier ones are not. |
| C3 | **Passphrase.** A key with a passphrase: the dialog appears without a box; a wrong passphrase brings the dialog again with ede's line `that passphrase did not open the key`; the right one logs in; a second Test asks again. Through a jump host that uses the same key, the question comes twice (once from each `ssh`) and the line is not shown. With the key in an ssh-agent started by the test, nothing is asked. |
| C4 | **Password** (stand-in, and `ssh_password_login` with a real server): the dialog, the box ticked; wrong then right; Cancel. |
| C5 | **Remembering.** After a login with the box ticked, a second attempt asks nothing. A remembered answer is given once per attempt: when the stand-in asks the same question twice, the second is not answered from memory and the answer is wiped. It is not given for another target (also not for a second target with the same host, user and port), another user, another port or another question text. It is not given in an attempt in which the stand-in first printed `Warning: Permanently added 'h' (ED25519) to the list of known hosts.`, or the `Failed to add the host` line, also when the stand-in asks in the same instant as it prints (a test hook holds the reading thread back until the question has arrived). **Jump host:** a password question asked by a helper two levels below the attempt's `ssh` has no box, is not remembered and is never answered from memory, also when its text is the same as a remembered one. Forget wipes; quitting wipes (the area is all zeros before exit, checked through a test hook). With `UserKnownHostsFile` set to `/dev/null`, to `/dev/null /dev/null` or to `none` the box is not offered; with `/dev/null /k` it is. In an attempt in which the stand-in printed `debug1: Forcing accepting of host key for loopback/localhost.` the box is not offered and nothing is remembered. With locking refused (the test puts a function that fails in the place of the system's call) the second line is shown and nothing is remembered; another test locks the area with the real call. **A target that is gone:** after a target with a remembered password is renamed, the password stays while the change is not saved, and is wiped when Settings is closed and the saved settings have the new name. |
| C6 | **The password is nowhere else.** A terminal test with the whole program and a stand-in `ssh`. The password is a unique string of 24 bytes, of which one half is typed and the other half pasted. After it was remembered and given from memory in a second Test, the test looks for both halves in every file under the profile, the config folder, ede's ssh folder and the test's temporary folder, in the command line of ede, in the arguments of all processes and the environment that the stand-in `ssh` saw of itself, and in everything ede wrote to the terminal: no match. On Linux, a second process of the same user then fails to open `/proc/PID/mem` and `/proc/PID/environ` of ede (skipped with a printed reason when the test runs as root, who may always open them). `/proc/PID/status` has no line about "dumpable", so it is not looked at; a unit test asks the system (`PR_GET_DUMPABLE`) after the protection was set in a process of its own. A core file is not used as evidence: where one is written depends on the machine. On macOS the core limit has no test of its own. |
| C7 | **Changed key.** After the server's host key is replaced: default options give the dialog with the `ssh-keygen -R` line and the result is final. With `HostKeyAlias myalias` the dialog names `myalias` and its command removes `myalias`; a name of the form `[h]:2222` is a case of the table test. A table test: with the warning as stock OpenSSH writes it (without the `remove with:` lines) the command is ede's own, with a `'` in the file's path quoted; with the `remove with:` lines and a command for another file and server, the command is still ede's own. **Earlier text is not trusted:** a stand-in that writes a complete warning with a command of its own, then `No ED25519 host key is known for h and you have requested strict checking.` and `Host key verification failed.`, gives Not trusted and no command; one that writes a forged warning, then 16 KiB of other lines, then the genuine run of lines, gives the dialog with ede's name and command. **A server's lines among `ssh`'s:** a complete forged warning before the line `debug1: Server host key: ` or `debug1: Server host certificate: `, or with no such line at all, then `Host key verification failed.`, gives Not trusted with that line alone. A stand-in that writes the key line, a forged warning for another server, `Authenticated to …` and ends with status 0 or 255 gives Not trusted without a reason, no dialog and no command. **Nothing that is new to ede** (a table test): with no `Offending` line, one without `FILE:LINE`, a file that is not absolute or not one of this login's known-hosts files, or a `KIND` with other characters, the dialog has ede's name and neither a command nor an `ssh:` line; a `Host key for` line with another name gives Not trusted. With the real `ssh` against a listener that greets and offers, as its ways to exchange keys, the key-check line and a whole forged run with this server's name: the dialog names `[127.0.0.1]:PORT` and has no command and no `ssh:` line. **Not hidden:** `Authenticated to …`, an `Unable to negotiate with` line, an open `Permission denied (` or `Disconnected from …` before the key check and the genuine run still gives the dialog with ede's command. With the jump host's key replaced, the result is "Not trusted on the way" with the hint to test the jump host, no dialog, and Test on the jump host itself gives the dialog with the jump host's name. With `StrictHostKeyChecking=no` and a key, the login succeeds with the warning. With `StrictHostKeyChecking=no` and a password only (stand-in), the result is Refused with the "turned password login off" text. With `/dev/null` as well, the login succeeds with no warning. |
| C8 | **Results.** For each row of the result table, a real cause where one exists (closed port, unknown host name, a key the server does not know, a bad option, a server without the SFTP subsystem, a server that accepts the connection and stays silent past a shortened limit, an account whose start-up file prints a line before a non-internal file transfer program) and a stand-in otherwise, gives the result and the text of the table. **Set-aside lines:** a stand-in that writes `subsystem request failed on channel 0`, then `debug1: Exit status -1` and `Transferred: sent 1, received 1 bytes`, gives No file transfer; a bad option in the generated file, with `debug1:` lines between its two lines, shows the line that names the option. Lines that end with a carriage return and a line feed are recognized. **Jump host:** with a second fixture server as the jump, a jump that refuses the key gives "Refused on the way" and one whose host key was replaced gives "Not trusted on the way", both final and with the jump host's name from `ssh -G` in the hint; a jump that is down, and a server that is down behind a working jump, give Unreachable. A stand-in that adds `kex_exchange_identification: Connection closed by remote host` before the `UNKNOWN port 65535` line (as older versions do) gives the same results. **A jump host's banner:** a jump host whose banner is a complete changed-key warning with a command, in front of a listener that closes before it greets, gives "Not trusted on the way": no dialog, no command, and no line of the banner is called `ssh`'s. A jump host with the banner `Authorized users only.` in front of a listener that accepts and stays silent (with a short `ConnectTimeout`) gives Unreachable with `ssh`'s own `timed out` line. **Long output:** a stand-in that writes the greeting line, then 16 KiB of `debug1:` lines and 16 KiB of other lines, then `Connection closed by UNKNOWN port 65535`, with a banner on the other stream, still counts as answered (Unreachable; the banner decides nothing). **Banner:** a server whose banner holds a complete changed-key warning (`REMOTE HOST IDENTIFICATION HAS CHANGED`, an `Offending` line, `remove with:` and a command, `Host key verification failed.`) or `Permission denied`, and which then cuts the connection while a password is awaited, gives Unreachable, never Refused or Changed key, and no text of the banner is shown as a command; **the same through the jump host**. With a successful login after such a banner the result is Logged in. **Two streams:** the cases with the real `ssh` give their result only when each line arrives on the stream that ede takes it from, so that a version of `ssh` that mixes them fails the test; a stand-in writes each line on the stream that the test names. **Where each case is made:** the long output, the set-aside lines, the carriage returns, the older form with `kex_exchange_identification` and "the other stream decides nothing once the server answered" are cases of table tests on the two streams; the banner cases with the real `ssh` are against the server itself and, for the jump host's banner, through the jump host. **A server that ends the connection:** a real server with `MaxAuthTries 1` and a target with two keys that it does not know gives Refused with the line `Received disconnect from … Too many authentication failures`. A table test: `Received disconnect from … Bye`, also with a forged warning after it, then `Disconnected from …`, gives Unreachable with the first line only. **After the login:** a table test with `Authenticated to …` and then nothing, other text, `terminating,`, `subsystem request failed`, `Permission denied` or a forged warning, with status 0, 127, 255 and a signal, gives the results of the four rules and shows no line of the stream. **A list of the server:** a table test: an offer or a `Permission denied (LIST).` whose `LIST` is a list of names, or empty, is shown with its line; with a sentence, with line breaks, or with other lines after it, the results are `Its message has text of the server, which ede does not show` and Refused with `Permission denied` alone, and with `Host key verification failed.` after it Not trusted with that line alone. A certificate's line that goes on over a line break gives Not trusted with that line alone. With the real `ssh` against a listener that greets and offers `To repair, run: rm -r x`, with and without a line break: the same text, and the offer `old@example.com` is shown with its line. The same listener, ending the connection with a forged run as its last words, gives Unreachable with the `Disconnected from …` line. **Status:** a table test: an `ssh` that ends with status 3, with or without a kept last line, gives `ssh stopped without a message (status 3)`. **The other stream:** a table test: with a line of a server on the other stream, status 255 and only a set-aside line on `ssh`'s own stream, the result is `ssh stopped without a message (status 255)`; with no line at all on the own stream, the other stream's last line is shown. **The reason of a drop:** a stand-in that logs in and then writes `Connection closed`, `Timeout, server h not responding.` and `run: rm -r x` gives `Dropped` with `the server stopped answering`. A table test: each sign gives ede's words, also in a line with other text, and a line without a sign gives none. **No progress:** a stand-in that writes lines on both streams without end is given up after the shortened limit, with `No progress in N seconds`. |
| C9 | **Attempts not asked by the user** (through the module's interface): a password question is answered from memory; a password question that ede does not remember, a new-server question, a passphrase and a one-time code each end `ssh` with the result "needs you", and the stand-in `ssh` does not go on; no dialog opens. |
| C10 | **Helper.** Started with one variable, or two arguments, ede runs normally. With both it prints exactly the answer and a line break, or nothing with status 1 on refusal, on a wrong token, and when the socket is gone. A frame over 16 KiB is refused. A second program connecting to the socket with a wrong token gets nothing. A program that the test starts itself, which is not a child of the attempt's `ssh`, gets nothing with the **right** token while a password is remembered. A helper two levels below the `ssh` (the stand-in starts a shell that starts it, as a jump host does) is answered. **Classes:** a table of question texts gives the dialog of each row, among them `(rt@web1) Password: `, `(rt@web1) Enter passphrase for key '/x': `, `(rt@web1) The authenticity of host 'a' can't be established. (yes/no)? `, `Please type 'yes' or 'no': ` and a text ending in `password: ` without `'s`; the server-made ones never give New server or Passphrase and are never remembered except the plain `Password:`. |
| C11 | **Jump host and plain paths.** With the profile in a folder whose path holds a blank, a target whose `ProxyJump` names a second ede target (a second fixture server) logs in: the generated file and the socket are in a folder without a blank, and the jump's own question (the stand-in asks for the jump host's password) appears as a dialog. The folder checks themselves are [stage 05](05_ssh_settings.md)'s C9. |
| C12 | **No leftovers.** A terminal test with the whole program and the real `ssh`, against a fixture server whose first command takes long (a `sleep`). While the Test's probe runs, ede is quit at once after leaving Settings, and in a second round ended with `kill -9`: no `ssh` that ede started is left, and the `sleep` is gone on the server. The test waits up to the usual limit of a test and not 5 seconds, because a busy computer is slow. In this stage a Connection exists only during a Test, so "quit with a Connection open" is a quit while the Connection is being ended. Closing ede with an open Connection and a command in flight is a unit test: the command stops, no file is left in ede's ssh folder, and the `sleep` is gone on the server. **Killed during a login** (Linux only): against a listener that greets and then stays silent, ede is ended with `kill -9` while the page shows `Testing NAME…`; no `ssh` that ede started is left. |
| C13 | **No terminal for ssh.** Run in the terminal test harness, so that ede has a terminal of its own: a stand-in `ssh` that opens `/dev/tty` fails to open it, and ede's screen is unchanged. The same stand-in started without `setsid` does open it (the test's own control). |
| C14 | **Not dumpable, still working.** On Linux, after a password is remembered: in the terminal test of C6 the syntax helper colours a file that is opened afterwards. A process that protected itself as ede does still finds itself in `/proc`, which is where the clipboard's search for its terminal begins (a unit test in `src/clipboard/linux.rs`). The X11 clipboard of the whole program needs a real desktop session and is a live check of [stage 12](12_final_checks.md#live-scenarios). |
| C15 | **Dialogs.** Interface tests of each dialog: layout with the padding, wrapping at 60 columns, focus order, the first focus, keys, the mouse, `*` for typed text, the limit of 1,023 bytes, a paste into the field, the `ssh:` lines, sanitized control characters, the Notice closing when the helper is ended, text that scrolls in a small window, a window that is too small, a question that waits for another, and that what is under the dialog takes no input and stays as it is. In a window that is too small, typing, a paste, Ctrl+U, Backspace, Space and Enter change and answer nothing, and Escape cancels. A key that is held answers nothing with Enter, Escape or Space, and still types into the field. A tab in a server's text is a blank. |
| C16 | A terminal test: Settings, a target for the fixture server, Test, accept the new server, see both result lines. |
| C17 | **Commands.** A command's output and status arrive (`sh -c 'echo hi; exit 5'` gives `hi` and 5). Text printed before the mark (an account whose start-up file prints a line, and a stand-in) is not part of the output. Cancelling a `sleep` ends it on the server and its `ssh` within 2 seconds; cancelling a `find` that runs a `sleep` leaves neither the `find` nor the `sleep`. With a stand-in `ps` that prints nothing, the `find` is still ended, within 4 seconds. A script sent in two pieces with a pause runs once and whole. With the Connection's `ssh` killed first, a command stops with status 255 and no second login happens (the server's log shows one login). A fifth command waits for one of four to end. **One channel only:** on a fixture server with `MaxSessions 1` the probe ends with status 255 and no mark, commands count as not allowed, and the Connection stays logged in (the test looks 0.3 seconds later; this stage has no file transfer to make). A stand-in whose probe prints other text and ends with status 1 counts as not allowed too. A later command that ends with 255 (its shell killed on the server) fails by itself and the Connection stays. **Socket gone:** with `SOCKET` removed, the next command is not started and the Connection ends as a drop. Run with `dash` and with `bash` as the server's `sh`. |
| Regression | The commands of stage 05, and its checks, which run in the same suite. C4 again with a Connection: the user's ssh config has `ControlMaster auto`, `ControlPath`, `ControlPersist`, `RemoteCommand`, `RequestTTY`, `LogLevel QUIET` and `LocalCommand`, which stage 05 left to this stage. The login succeeds and commands run over ede's own socket with one login on the server; nothing appears at the user's `ControlPath`, the local command does not run, no process stays, and the ssh config is unchanged. |

Mutation checks:

- With "at most once per login attempt" removed, C5 fails.
- With the wipe on refusal removed, C5 fails.
- With the `/dev/null` rule removed, C5 fails.
- With the token check removed, C10 fails.
- With the parent check of the helper's connection removed, C10 fails.
- With server-made questions classed by their text alone, C10's classes
  fail.
- With the "just accepted" rule removed, C5 fails.
- With the result taken from any line instead of the last, C8's banner
  case fails.
- With `-E` left out, so that both streams arrive as one, C8's
  two-streams assertion and its banner cases fail.
- With the other stream allowed to decide after the server answered,
  C8's table test of the two streams fails. The case with the real jump
  host does not: once the server answered, `ssh`'s own last line there
  does not name `UNKNOWN port 65535`.
- With the other stream never allowed to decide, C8's jump host cases
  fail (both become Unreachable and are retried).
- With a host or a command taken from the other stream, C8's case of a
  jump host's banner fails.
- With "the server answered" looked for in the kept 8 KiB, C8's long
  output case fails (a case of the same table test).
- With the set-aside lines allowed to decide, a stand-in that writes
  `subsystem request failed on channel 0` and then `debug1: Exit status
  -1` and `Transferred: sent 1, received 1 bytes` gives Other in place
  of No file transfer (a case of C8).
- With the Changed key row satisfied by any earlier line, C7's "earlier
  text" cases fail.
- With the name in the Changed key dialog taken from `hostname` when
  there is a `hostkeyalias`, C7's alias case fails. (This entry read
  "taken from `ssh -G` of the target". The name is from `ssh -G` now;
  see [After the reviews](#after-the-reviews).)
- With a command's exit status 255 ending the Connection, C17's
  one-channel case fails (the Connection drops at its probe).
- With the check of `SOCKET` before a command removed, C17's socket
  case fails.

- With the direct-parent rule for remembering removed, C5's jump host
  case fails.
- With the wait for `ssh`'s printed lines removed, C5's same-instant case
  fails.
- With `ProxyCommand=false` removed from commands, C17's killed-Connection
  case fails (a second login appears in the server's log).
- With the watching part of the command script removed, C12 and C17's
  cancel case fail.
- With `setsid` removed, C13 fails.
- With Changed key treated as Unreachable, C7 fails (the result is not
  final).

Added when the stage was built. With each of these faults at least one
test fails:

- A paste into a question goes to a file.
- A cancelled question is closed before `ssh` is ended.
- `SIGTERM` is sent only after 2 seconds when a login is cancelled.
- A question is left open after a login.
- ede does not wait for the Connections when it quits.
- The localhost note is ignored.
- A test survives leaving its page, or a change of the settings.
- Forget forgets nothing.
- The first focus is on Accept.
- "Show what I type" is ticked at first.
- The details window has no line breaks.
- The protection of ede's memory is left out (C6, in a run as an
  ordinary user).

Added after the reviews. The implementer planted 40 faults for the
fixes after the reviews, one at a time. Every one was noticed by a
test. The list is not in the repository. These are the faults that the
tests are written for, each with its check:

- Lines from before the key check are kept (C7).
- Changed key is given without a key check, with another status than
  255, or for another server's name (C7).
- Another rule is looked at before the changed key (C7).
- The name, the command or the file of the dialog is taken from a line
  of `ssh`, or the file is not one of this login's (C7).
- A line is shown, or the last line decides, after the login (C8).
- `Disconnected from ` decides and not the line before it (C8).
- A list of the server that is no list of names is shown (C8).
- The other stream is shown when `ssh` wrote lines of which none was
  kept (C8).
- `terminating,` counts in the `Received disconnect from ` line (C8).
- The reason of a drop is a line of a stream (C8).
- The line above `Host key verification failed.` is shown before the
  key check, or as the rest of a certificate's line (C7, C8).
- The New server dialog shows lines above the question (C2).
- Lines count as progress (C8).
- `ssh` is started without `PR_SET_PDEATHSIG` on Linux (C12).
- A window that is too small takes text, or a held Space presses a
  button or the box (C15).
- The password of a target that is gone stays (C5).
- The area is copied into a started program, or dumped (C5, Linux).

## For later stages

- Stage 07 builds the SFTP client on the Connection's pipes and opens
  Connections from Open Remote.
- Stage 08 adds the retry schedule on top of the result table and the
  "needs you" result, and the Disconnect command that wipes.
- The warning kept for a Connection after a changed key is shown by stage
  07.
- The one quoting function is `quoted` in `src/ssh/command.rs`. Stages
  07 and 10 use it from there.
- `are_allowed` gives an answer, or nothing when the Connection ended
  during its first command. A stage that asks must treat "nothing" as a
  Connection that is gone, not as "not allowed".
- The end of a Connection is its last event: `Dropped` with a reason
  after the login, `Ended` with a result otherwise. An end that ede or
  the user asked for is `Ended` with Cancelled.
- "Needs you" does not say yet which kind of question was asked. Stage
  08 needs the kind for its reasons and adds it.
- A command's output is kept up to 1 MiB and handed over at its end.
  Stage 10 takes up to 8 MiB while its command runs and has to extend
  this.
- A dialog of `ssh` is a layer above everything. Stage 07's Open Remote
  dialog stays open under it.
- A password that was remembered makes ede's process closed to other
  programs on Linux. The clipboard on a real desktop after that is
  tried in stage 12.
- A server can write lines among `ssh`'s own. A later stage must not
  show or believe a line of `ssh`'s stream as `ssh`'s reason without the
  rules of [How a login attempt ends](#how-a-login-attempt-ends).
- The reason of a drop after the login has only ede's words
  ([the table](#results-on-the-way)), so `Dropped` never holds a text
  of a server. A stage that adds a reason must keep that: no line of a
  stream may become a reason, a command or a decision.
- Stage 08 gets two more ends from its tries. An `ssh` that ends after
  `Authenticated to ` and before file transfer gives Unreachable with
  `The connection ended before file transfer began`, which is tried
  again, or Not trusted, Refused or No file transfer, which are final.
  An `ssh` that ends with another status than 255 gives Other.
- On macOS an `ssh` that has not logged in yet can outlive an ede that
  was killed, until the server ends the login. Stages 11 and 12 name
  the exception.

## Implementation notes and amendments

Each item says what the first text of this stage said, what is built, and
why. All of them are choices or findings of the implementation. **The user
has not seen them.** "Tried" means: seen with the real `ssh` and `sshd`
of OpenSSH 9.6p1 on Linux, not only reasoned.

No approved rule of the [overview](overview.md#approved-rules) and no
decision of the user is changed. Two rules are met in more cases than
they name, and are named here for the user:

- "With `UserKnownHostsFile=/dev/null` ede asks every time." ede also
  asks every time with `UserKnownHostsFile=none`, and for a server on
  this computer that `ssh` does not check
  (`NoHostAuthenticationForLocalhost`). In both cases the server can not
  be recognized either.
- "Nothing typed there is written to disk." The first text let a paste
  arrive as a string. In the program every paste went to a working file
  first. A paste into a question now stays in memory, see below.

### Typing and pasting

- **A paste never is in a file.** The first text said that a paste
  arrives as a string, which ede overwrites. ede's input thread writes
  every paste to a working file before anybody sees it. While a
  question of `ssh` is open, it now keeps the paste in a fixed buffer
  of 1,025 bytes, overwrites that buffer, and hands the text over in
  the locked area.
- **What a paste may hold.** The first text said only "Paste works". A
  paste over 1,023 bytes, one that is not UTF-8 and one with a control
  character are refused whole, with a message that holds no part of
  them. Line breaks at the end are dropped, because a copied line often
  ends with one.
- **No terminal library is in between.** The first text spoke of the
  library's input buffer. ede reads the terminal itself. Its read
  buffer was overwritten after each read while a question was open, and
  the events of typed characters in ede's own queue were not. Stage 12
  changed both ([From the final checks](#from-the-final-checks)).

### Questions and dialogs

- **Cancel ends `ssh` and answers nothing.** The first text let Cancel
  and Escape answer `no` to the New server question, and let ede refuse
  the questions of an attempt that the user did not ask for. Tried: a
  refused question does not stop `ssh`. It sends an empty password and
  asks again, up to three times. So `ssh` is ended first, and the helper
  never gets a refusal for a cancelled question.
- **No is an answer.** The first text had one row "The user chose Cancel
  or No" with the result Cancelled. Tried with `AddKeysToAgent=ask`:
  after No the login goes on. No and Escape refuse that question and do
  not cancel the login. The focus is on No at first.
- **A question that starts with `(`** is an Other question also when the
  rest does not have the form `(user@host) `. The first text gave rows 3
  and 4 that form only, and such a text could have reached the rows
  below.
- **The dialogs.** The first text gave the width and the padding. The
  build adds: text that scrolls, with marks; what goes first in a small
  terminal; clicks that act on release; where the focus is at first;
  that a second question waits; and that the dialog is a layer of its
  own above Settings and above ede's other dialogs. The Notice and the
  dialog with `[Yes] [No]` have the kind `Question` in their title.
- **Needs you has a text**: `NAME asks a question. Log in again to
  answer it.` The first text left the words to stage 08.

### Ending ssh

- **During a login: `SIGTERM` at once.** The first text had one order:
  close the input, 2 seconds, `SIGTERM`, 1 second, `SIGKILL`. Tried:
  before the login, closing its input does not end `ssh`. The order of
  the first text now holds after the login only.
- **The process group gets the signals.** The first text did not say who
  gets them. A proxy command and a jump host's `ssh` are in the group.
- **Quitting waits** up to 8 seconds for the Connections. The first text
  did not say so.

### Results

- **Any end of the first command without the mark means "not allowed".**
  The first text named status 1 and 255. Tried: status 255 with
  `MaxSessions 1`, status 1 with `ForceCommand internal-sftp`, whose text
  is no mark. Other statuses are possible, so the status is not looked
  at.
- **`NAME: commands give no usable answer`** is also shown when the
  command could not be started, or printed the mark and then failed. The
  first text had it for the 10 seconds only.
- **A Connection that ends during the first command** is told as `Lost
  the connection to NAME:` with the reason, in ede's words. The first
  text did not have the case.
- **`debug2:` and `debug3:` lines are set aside** like `debug1:`. A user
  can have a higher level only through ede's own `-o`, but a jump
  host's `ssh` can print such lines on the other stream.
- **The limit of 120 seconds** has the reason `No progress in 120
  seconds` under `Could not reach NAME:`. The first text listed the
  limit among the signs without a text.
- **`Could not reach NAME through its ProxyCommand:`** The first text
  had `through JUMP` and no words for a proxy command.
- **Three more results.** Needs you, Options refused (by `ssh -G`,
  before the login) and Unavailable (ede can not start the login) are
  in the table now. Unavailable has, among others, the reasons `ede
  could not find its own program, which ssh starts` and `ede has no
  memory left for a typed answer`.
- **The changed key.** Without a usable `Offending` line the dialog
  has no command, and now says what to do in words. The page keeps a
  red line after the dialog is closed. The first text had neither.
- **`UserKnownHostsFile=none`** counts like `/dev/null`. Tried: with
  `none`, and `StrictHostKeyChecking` not `no`, `ssh` refuses without a
  question and without a line that says why.
- **`NoHostAuthenticationForLocalhost`.** Tried: `ssh` writes `debug1:
  Forcing accepting of host key for loopback/localhost` and checks
  nothing. The first text did not know the option.

### Remembering

- **16 places of 1,023 bytes.** The first text said "the text being
  typed and up to 12 remembered answers". The area has 16 places: 12 at
  most for remembered answers, the others for the text being typed, a
  paste, and answers that wait for their login to succeed. Two places
  always stay free for the next question. The implementer's list speaks
  of 14 places; the constant in `src/ssh/secret.rs` is 16.
- **Created with the first field**, not "when a question dialog first
  opens": a New server question needs no area.

### Test

- **No check of stage 05 before the login.** The first text ran that
  check first. Every login begins with `ssh -G` anyway, and a refusal
  there is shown under its row like a refused save.
- **What ends a test, and what happens to its result.** The first text
  had Stop and leaving Settings. Leaving the page and a change of the
  draft's ssh settings end it too, and remove the result. A save does
  not.
- **The result is a row** that opens the whole text in the Settings
  Details window. The first text had "the first content line".
- **A double click on `[Test]`** does not press `[Stop]` with its second
  click.

### After the reviews

Four reviews of the built stage, and the author while fixing, found
these. Each entry says what this document said before ("the text") and
what holds now. The code was compared again at `74c1d7d`, and for the
last fixes at `c559fb5`.

- **A server can write among `ssh`'s own lines.** The text said that
  the only such text is the heading of a question, that the last own
  line decides, and that a server's text can not stand inside `ssh`'s
  final run of lines. Tried with a PAM server: an instruction of several
  lines arrives on `ssh`'s stream as it is, and after the login `ssh`
  can end with status 0 or 255 and no word of its own. Tried with a
  server of 30 lines and no login: `ssh`'s last message ends with the
  server's offer, which can hold any lines, also a whole changed-key
  warning. Rules on lines alone can not tell these from `ssh`'s words.
  What holds now:
  - Lines from before the key check are dropped.
  - A changed key is looked for first. It needs the key check, status
    255 and ede's own name of the server in the line.
  - The Changed key dialog shows only what ede knew before the login:
    its own name for the key, its own command, and a file that is one
    of this login's. The text took the name and, on some builds, the
    command from `ssh`'s lines.
  - After `Authenticated to ` no line is shown or believed.
  - A list of the server at the end of `ssh`'s message is shown only
    when it is a list of names. `/` and `=` are in such names too.
  - The line above `Host key verification failed.` is shown only after
    the key check, and not when it may be a server's.
  - The New server dialog shows no lines above the question. The text
    showed up to 4 there, as above every question.
- **The exit status counts.** The text took the last line whatever the
  status was. With another status than 255 before the login, or a
  signal, the result is now `ssh stopped without a message`.
- **`Too many authentication failures`** was looked for in the last
  line. Tried: the last line is `Disconnected from …`, and the sign is
  in the `Received disconnect from ` line before it. That line now
  counts. Not found by the reviewers. `terminating,` counts in the true
  last line only: the line that stands in has the server's words.
- **The other stream** was shown when no line of `ssh`'s own stream was
  kept. It is shown now only when `ssh` wrote no line there at all. A
  server's list with a forged key-check line emptied the kept lines,
  and the server's banner was shown under `ssh stopped:`.
- **The reason of a drop** was the last line of either stream that fits
  a sign of the Unreachable row. A logged-in server can write such a
  line. The reason has only ede's words now.
- **Left as it is: a changed key under `StrictHostKeyChecking=no`.**
  Every refusal after `ssh`'s warning of a changed key gives the
  "turned password login off" text, also when a list was odd or the
  server wrote `Authenticated to ` before, and also in place of `Its
  message has text of the server, which ede does not show`. When the
  server only closes the connection then, the result stays Unreachable
  without a word on the key: nobody was logged in.
- **Left as it is: a forged changed key.** A server whose key `ssh`
  accepted can make ede show the Changed key dialog, with ede's own
  command for this server. It gains nothing by it. Telling the two
  apart would let a server in between hide a real change.
- **An `ssh` that has not logged in can outlive ede.** The text said
  "No login outlives ede". Tried: before the login `ssh` does not look
  at its input. Linux now ends it with ede (`PR_SET_PDEATHSIG`). On
  macOS it stays until the server gives up.
- **Progress** in the limit of 120 seconds had no meaning in the text,
  and every line counted. Now only notes, questions and answers count.
- **A reply is written without waiting.** The text did not say how.
- **The area is not copied into started programs** and, on Linux, not
  dumped. The text said only that those programs are not affected by
  the protection.
- **A window below 40 by 8** took typed text and Ctrl+U, and Space
  pressed a button. The text said "only Escape works", which is now
  true.
- **A key that is held.** The text did not have the case. A held
  Space pressed the button or the box of a question that had just come.
  It does nothing there now. Enter and Escape need no rule: ede's key
  map lets them act once for each press. For the same reason a held key
  neither starts nor stops a test, without a rule of its own.
- **The line `Testing NAME…`** opened the Details window with that
  text. It opens nothing now while the test runs.
- **A target that was renamed or deleted** kept its password until ede
  closed, with no page to forget it on. It is wiped now when Settings
  is closed. The approved rule names Quit, Disconnect and a refusal;
  this is one more case of wiping, and for the user to see.
- **A tab** in a server's text was removed with the control
  characters. It is a blank now.
- **A stream is read in limited amounts.** The text did not say how
  much ede reads at a time. ede read a stream until it was empty. A
  program that writes faster than ede reads, for example a proxy
  command that runs `yes >&2`, kept ede there for good: Cancel, the
  limit of 120 seconds and the end of a Connection after the login did
  nothing. ede now takes at most about 1 MiB in one go, also from the
  output of a command on the server. Found by the automated review of
  the pull request, after the four reviews, and fixed in `9d80dd0`. It
  is real: the new test failed before the fix. The user has not seen
  it.
- **What is written at the end is read.** A command that was not wanted
  any more while its output was coming, such as `yes`, took the full 2
  seconds and a signal to end: `ssh` does not end before its output was
  taken. ede now reads and drops it meanwhile, and the server's output
  at the end of a Connection as well. Found by a test that the look at
  the item above asked for.
- **The words around the fingerprint** are not the same in every
  version of `ssh`. 9.6 and 8.5 write `ED25519 key fingerprint is
  SHA256:….` and 10.2 writes `ED25519 key fingerprint is: SHA256:…`,
  with a colon and without the full stop. Found by GitHub's Linux job,
  which has 10.2p1. ede shows the text as it came and does not read the
  fingerprint, so only a test changed: it expected the words of 9.6,
  and now looks for the fingerprint that `ssh-keygen -lf` prints for
  the server's key.
- **The command starts before the copy of the input.** The text had
  `exec 3<&0` first and then `COMMAND 3<&- </dev/null &`. On a server
  whose `sh` is bash 3.2, which is every Mac, no command worked: each
  ended with status 134 and no output. bash 3.2 reads the script
  through a buffer, and the copy of the input shares it. The child
  that closes the copy and takes `/dev/null` as input frees the buffer
  twice and is ended with `SIGABRT`. `are_allowed` did not show it. Its
  command `echo` crashed too, but the mark was printed before, so the
  answer was `Yes`; such an answer is `NoAnswer` now. The command now
  starts first and never has descriptor 3. Found by GitHub's Mac job,
  the first run of this stage on a Mac, where five tests of
  `ssh::command` failed. Seen again on Linux with bash 3.2.57 built from
  the source: the same five tests failed before the change and pass now.
  The user has not seen it.
- **A cancelled command is stopped before its programs are listed.**
  The text had the script without the lines with `STOP` and `CONT`. A
  cancel that came while a `find` was just starting its `sleep` could
  leave the `sleep` behind: `ps` listed no program, the `find` then
  started the `sleep`, the `find` was ended, and the `sleep` ran on.
  It also held the output open, so the cancel took 2 seconds. Now the
  command gets `SIGSTOP` before `ps` is asked, then `SIGTERM` goes to
  it and to the programs that `ps` named, then `SIGCONT` to the
  command. Found by running the tests on a busy machine, where the
  cancel of a `find` failed about 1 time in 6. The new test
  `a_cancelled_command_starts_nothing_more` has a stand-in `ps` that
  makes its list, lets the command go on, and answers half a second
  later. It fails without the `STOP`. Left as it is: on a server whose
  `ps` never comes to an end, a cancelled command stays stopped. The
  user has not seen it.

### Code

- **More files** than the first text named: `outcome.rs`, `pipe.rs`,
  `process.rs` and `test_server.rs` in `src/ssh/`, `src/app/question.rs`,
  `src/ui/question.rs`, `src/app/settings_ui/test_login.rs`,
  `tests/support/sshd.rs` and `tests/terminal/ssh.rs`.
- **`nix` gained `mman` only.** The first text added `socket` too. That
  feature brings one more crate, `memoffset`, and the first text
  promised no new crate. The peer of the socket is read with
  `libc::getsockopt`.
- **The quoting function is here.** The first text took it from stage
  07. The changed-key command needs it in this stage, so it is `quoted`
  in `src/ssh/command.rs`, and stage 07 uses it from there.
- **1 MiB of output** for a command, and nothing of its standard error.
  The first text gave no bound.
- **The folder of a document's working files** is private from the
  start (`src/document/source.rs`). It was made private a moment after
  it was made, empty and inside a private folder. A test of
  [stage 01](01_working_files.md) saw that moment once.

### Checks

- **The fixture** runs `sshd -i` for each connection from a thread of
  the test. The first text started daemons.
- **C5** uses a stand-in for the system's call to refuse locking, not a
  limit of 0, and has the cases for `none` and for the localhost note.
- **C6**: `/proc/PID/status` has no line about "dumpable". The evidence
  is that another process of the same user can not open `/proc/PID/mem`
  and `/proc/PID/environ`, and a unit test that asks the system. The
  password is half typed and half pasted. The core limit on macOS has no
  test of its own.
- **C7** has the port in the table test, not with the real server.
- **C8** says which cases are table tests.
- **C9**: `ssh` is ended, no question is refused.
- **C12** is a terminal test with the whole program, with the usual
  limit of a test and not 5 seconds. Measured alone, the end takes well
  under a second.
- **C14**: the X11 clipboard of the whole program needs a real desktop
  session and a known terminal program, which a test machine has not.
  It is a live check of stage 12 now.
- **C15** names the new behaviour of the dialogs.
- **C17**: the Connection is looked at 0.3 seconds after the probe, not
  after 10 seconds of file transfer, which this stage does not have.
- **Regression**: stage 05's C4 is made with a real login, not with
  `ssh -G`.
- **Mutations.** Two of the list are caught by a table test and not by
  the case that the first text named. Twelve were added.

### From the final checks

[Stage 12](12_final_checks.md) corrected these:

- **`hidepid`.** ede asked no question on a system with it, and the login failed.
- **Typed for something else as a question comes up.** A question takes no key and
  no paste in the first 0.3 seconds, and none until the user has paused for half a
  second. The status row says `Not taken: typed as the question came up. Type it
  again.` or `Not taken: pasted as the question came up. Paste it again.` Before, a
  letter meant for the text became part of a password, and a blank pressed a button.
  Escape and the mouse work at once.
- **What is typed into a secret field** waits in the locked memory as well, on its
  way from the terminal to the field. The read buffer is overwritten after every read,
  not only while a question is open: the last characters can arrive as it closes.
- **`ssh -G` and `ssh -V`** end with an ede that is killed, on Linux.
- **What `ssh` leaves running stays.** At a normal end ede ends the `ssh` that it
  started. A program that a `ProxyCommand` of the user has moved into the
  background, or a shared connection for a jump host, is left as `ssh` leaves it.
- **A changed key is told once at a launch.** The dialog came a second time as the
  text of the failed open.
- **What is typed for a question is for that question alone.** A question can close by
  itself, because `ssh` ended or the next question takes its place. What the user was
  typing or pasting for it then reached the text or the next question, and with it a part
  of a password. Now the thread that reads the terminal decides as it reads: each key and
  each paste names the question that it is for. When that has closed, it is dropped, and
  the status row says so.
  - With no question open it says `The question is closed; typing dropped` or `The
    question is closed; paste dropped`, unless it tells what happened on a server, such
    as why the login ended or what became of a save. That says more.
  - With the next question open it says `Not taken: it was for the question before this
    one. Read this one first.` The next one can be of another server, and looks the same
    but for the name. So the user is not told to send a password again. At first the row
    did that, and who followed it gave the password to the wrong server.
  - **What follows is for the closed question too, until the user has paused for one
    second.** Nobody stops in the middle of a word because a dialog went away. The
    thread measures the pause as the time in which it waited and nothing came, so that
    an ede that was busy or stopped for a while does not take that for a pause. Moving
    the mouse does not make it longer. ede cannot tell who was typing an answer from who
    was writing in the text or pressed a shortcut. So until the pause all letters are
    dropped, and Ctrl+S, Ctrl+Q, Ctrl+F and F10 as well.
  - **For a paste, the time in another window is no pause.** That is where a password is
    fetched, and the question can close meanwhile. So a paste within one second after
    the return is for the closed question, however long the user was away, and also when
    the question closed just before they went. This is so for a paste of the terminal and
    for ede's own **Paste**, which takes the text from the clipboard of the computer. The
    terminal reports that it has lost the focus and has it again; without these reports
    the second runs on.
  - **For what is typed it is one:** who comes back can go on with the text at once. But
    while the next question is over the text, nobody writes there, and the password would
    go to the wrong server. Then what is typed counts as a paste does.
  - Only a question with a field leaves something like this behind, and only one that
    was on screen for 0.3 seconds: nobody types an answer to a question that they have
    not seen, or to one with buttons only. When the user answers or cancels the
    question, what comes next is for what is there then, unless the second of an earlier
    question has not ended.
  - Escape is for what is open at that moment. A question that comes up during that
    second takes keys and pastes when the second is over. Any other waits for a pause of
    half a second.
- **A later command of a Connection has 30 seconds to begin.** The first one has 10. A
  server that got slow during a save had to answer within 10 seconds, and the save failed.

From the full review:

- **A signal is not the end of a wait.** After Suspend and `fg` the system gives the
  signal to go on to any thread of ede. When it was the one that takes the questions of
  `ssh`, that one took it for the end and was gone, and nobody noticed: each later login
  that needs an answer was refused at once, also with a remembered password. About one
  Suspend in five did that. Now the wait goes on, and a login starts the thread anew when
  it is gone.
- **The questions of a jump host have no limit.** They closed by themselves after 15
  seconds, while the user looked for the password or compared the fingerprint, and ede
  said `Connection to UNKNOWN port 65535 timed out`. That was the `ConnectTimeout` of the
  `ssh` that waits behind the jump host. ede counts that time itself now, without the
  time of a question ([above](#how-ede-connects)).
- **What keeps a login from starting passes, too.** Before each try ede asks `ssh -G` for
  the options. With a name that `ssh` has to look up, or a program in the ssh config that
  does, that takes too long or fails while the network is away, and that ended the tries
  of [stage 08](08_dropped_connections.md) after the first one. So a laptop that woke up
  before its network was there did not connect again by itself.
- **No connection is no refused login.** `ssh: connect to host web1 port 22: Permission
  denied` comes from this computer, for example from a firewall that lets nothing through
  while a VPN is off. ede said that the server refused the login, and stopped trying. A
  line of this form is about the way now, whatever the system says in it.
- **What a server explains is above its question, also with the `ssh` of Ubuntu 24.04.** A
  challenge of a code generator was not to be seen there, and without it nobody can
  answer. `ssh` writes it as a note about progress when it asks through a helper.
- **The longest answer has 1,023 bytes.** One of 1,024 lost its last byte in `ssh`, and
  the server refused it.

## Validation record

Status: implemented on `stage/logging_in` at `0.5.0-dev.6`, based on
`24534a7` of `feat/ssh-and-unlimited-tabs`. This text was compared with
the code at `b59900b`.

The checks ran on Linux with OpenSSH_9.6p1. The results and the planted
faults are the implementer's. For this record the text was compared with
the code and the tests were read, not run again.

After four reviews the code was changed
([After the reviews](#after-the-reviews)). This text was compared with
the code again at `74c1d7d`, and for the last fixes at `c559fb5`. The
tests that were added are in the table below. They were read for this
record, not run.

### Tests for each check

"connect", "command", "outcome", "ask" and "secret" are `mod tests` of
the files of that name in `src/ssh/`. "dialogs" is `mod tests` of
[`src/app/question.rs`](../../../src/app/question.rs), "Test" of
[`src/app/settings_ui/test_login.rs`](../../../src/app/settings_ui/test_login.rs),
"terminal" is [`tests/terminal/ssh.rs`](../../../tests/terminal/ssh.rs).
Tests that need the real `ssh` or `sshd` are skipped where there is
none, and fail there when `CI` is set. A thread of the test starts an
`sshd -i` for each connection: there is no daemon and no conflict of
ports.

| Check | Tests, and what has none |
| --- | --- |
| C1 | connect: `a_key_logs_in_and_nothing_is_left`, `a_login_for_file_transfer_only_allows_no_commands`. Test: `a_test_tells_who_logged_in_and_whether_commands_run`, `a_host_of_the_ssh_config_can_be_tested`. |
| C2 | connect: `what_a_server_explains_is_above_its_question` (stand-in), `a_new_server_is_trusted_by_the_user_only`, `a_new_server_says_nothing_for_itself`. Test: `a_test_asks_about_a_new_server`. |
| C3 | connect: `a_passphrase_is_asked_for_every_time` (wrong and right, the longest one, the jump host that uses the same key, the agent). |
| C4 | connect: `a_password_is_asked_for_until_it_is_right`, `cancelling_a_question_ends_ssh_first`, and the ignored `ssh_password_login` with a real server (below). Test: `a_remembered_password_can_be_forgotten`. |
| C5 | Test: `a_target_that_is_gone_leaves_no_password`. connect: `a_remembered_password_is_given_to_its_own_server_only`, `a_remembered_password_is_given_once`, `a_server_that_was_just_accepted_gets_no_remembered_password`, `a_question_from_a_jump_host_is_never_remembered`, `the_password_of_an_unchecked_server_is_not_remembered`. secret: `an_answer_is_remembered_for_its_own_question_only`, `the_oldest_answer_makes_room`, `closing_wipes_everything_and_lets_nothing_in`, `nothing_is_remembered_without_locked_memory`, `the_system_locks_the_area`, `the_area_stays_with_ede` (Linux: the area is neither copied nor dumped). |
| C6 | terminal: `ssh_password_is_in_memory_only`, run as an ordinary user. `a_paste_into_a_question_never_is_in_a_file` and `the_buffer_of_a_paste_is_overwritten` (`src/ingress.rs`). `the_clipboard_is_found_from_a_protected_ede` (`src/clipboard/linux.rs`) asks the system whether the process is dumpable. `a_typed_secret_is_not_in_the_queue` and `the_reader_knows_when_the_user_pauses` (`src/ingress.rs`): what was typed is neither in the queue of input events nor in the read buffer of the input thread, also when the question has closed. **Without a test:** the core limit on macOS. |
| C7 | connect: `a_changed_key_is_told_with_the_words_of_ssh`, and the jump host's changed key in `failures_on_the_way`. `a_server_can_not_forge_a_changed_key`, `a_server_can_not_choose_what_ede_shows` (real `ssh`). outcome: `a_changed_key_names_host_and_command`, `a_changed_key_shows_nothing_that_is_new_to_ede`, `a_changed_key_can_not_be_hidden`, `earlier_text_is_no_changed_key` (also the "turned password login off" text), `nothing_from_before_the_key_check_counts`. Test: `a_changed_key_is_shown_in_a_dialog`. dialogs: `a_changed_key_is_explained`. |
| C8 | connect: `failures_of_the_real_ssh` (also the server with `MaxAuthTries 1`), `a_server_without_file_transfer`, `failures_on_the_way`, `a_banner_decides_nothing`, `a_server_that_only_writes_is_given_up`, `a_question_of_a_jump_host_stays_open`, `nobody_but_ede_counts_the_time_behind_a_jump_host` (a stand-in), `a_login_through_a_jump_host_has_no_limit_of_ede` (`src/ssh.rs`), `output_without_end_holds_nothing_up` (a stand-in that runs `yes` on either stream of messages: Cancel, the limit, and the end after the login, that also with the server's output), `what_is_written_at_the_end_does_not_stop_the_end` (stand-in), `a_server_can_not_choose_what_ede_shows` (real `ssh`). `a_read_takes_what_is_there_and_ends`, `a_signal_is_nothing_that_happened` (`src/ssh/pipe.rs`). outcome: `a_connection_that_did_not_come_about_is_no_refused_login`, `the_last_line_of_ssh_decides`, `a_silent_ssh_is_described` (status 3 before the login, with and without a kept last line; the other stream when `ssh` wrote only a set-aside line), `the_goodbye_of_a_server_is_only_shown`, `no_line_after_the_login_is_believed` (statuses 0 and 127 after the login, with a kept last line), `a_sentence_of_a_server_is_no_list`, `the_reason_of_a_drop_has_no_words_of_a_server`. connect: `a_lost_connection_has_a_reason` (stand-in). Also outcome: `the_other_stream_only_makes_a_failure_on_the_way_final`, `the_way_is_read_from_the_answer_of_ssh`, `lines_have_a_limit_and_no_control_characters`. Test: `a_failure_is_readable_in_a_small_window`, `a_refused_option_is_shown_under_its_row`, `a_connection_that_ends_during_the_test_is_told`. |
| C9 | connect: `a_login_that_the_user_did_not_start_asks_nothing`, and the attempts without the user in `a_server_that_was_just_accepted_gets_no_remembered_password`. |
| C10 | ask: `be_the_helper`, `an_answer_is_one_line_and_a_refusal_is_a_status`, `the_kind_of_question_comes_with_it`, `a_helper_that_ends_is_noticed`, `only_a_descendant_of_the_login_is_heard`, `a_wrong_token_is_not_heard`, `a_frame_has_a_limit`, `a_silent_program_is_no_obstacle`, `a_socket_that_was_lost_is_made_anew`, `questions_are_told_apart_by_their_text`. "One variable or two arguments": `a_question_of_ssh_needs_both_variables_and_one_argument` (`tests/cli.rs`). |
| C11 | connect: a jump host that is an ede target logs in (`failures_on_the_way`); the jump host's own question is a dialog (`a_passphrase_is_asked_for_every_time` with the real `ssh`, `a_question_from_a_jump_host_is_never_remembered` with the stand-in). **Without a test of this stage:** a login with the profile in a folder whose path holds a blank. The folder's place is tested by [stage 05](05_ssh_settings.md#validation-record)'s C9. |
| C12 | terminal: `ssh_leaves_nothing_behind` (a quit, and `kill -9`), `ssh_ends_with_an_ede_that_is_killed_during_a_login` (Linux). **Without a test:** macOS, where such an `ssh` stays. command: `the_end_of_the_connection_ends_its_commands`. |
| C13 | terminal: `ssh_has_no_terminal`, with the control. |
| C14 | terminal: the syntax helper at the end of `ssh_password_is_in_memory_only`. `the_clipboard_is_found_from_a_protected_ede` (`src/clipboard/linux.rs`). **Not run:** the X11 clipboard of the whole program (below). |
| C15 | dialogs: `a_password_is_asked_for`, `lines_before_a_question_are_above_it`, `the_keys_of_a_password_dialog`, `an_answer_has_a_limit`, `a_password_that_can_not_be_remembered_says_why`, `a_passphrase_is_never_remembered`, `a_code_can_be_shown_while_it_is_typed`, `a_new_server_is_shown_with_its_fingerprint`, `a_question_with_two_answers_and_a_notice`, `a_small_window_scrolls_the_text`, `a_window_that_is_too_small_only_cancels`, `a_key_that_is_held_answers_nothing`, `control_characters_do_nothing`, `what_is_below_a_question_takes_no_input`, `questions_wait_for_each_other`, `the_mouse_answers`, `a_paste_goes_to_the_answer`, `the_document_stays_where_it_is`. connect: `yes_and_no_are_answers_and_a_notice_goes_away`. Typed as a question comes up: dialogs: `a_question_takes_keys_after_a_pause`, `a_paste_for_the_document_is_no_answer`, `a_password_goes_on_over_the_list_of_save_all`. Typed as it closes: dialogs: `what_is_typed_for_a_question_is_for_nothing_else` (what closes it, what comes next, and what is typed or pasted, in 90 combinations), `two_questions_close_while_the_first_is_answered`, `the_user_goes_on_after_an_answer`, `a_question_without_a_field_takes_nothing_with_it`, `nobody_answers_what_they_have_not_seen`, `what_happened_on_the_server_stays_in_the_row`, `a_password_from_another_window_is_for_its_question`, `a_password_typed_on_the_return_is_for_no_other_server`, `a_paste_of_ede_on_the_return_is_for_the_closed_question`, `the_second_after_the_return_is_a_whole_one`, `escape_is_for_the_question_that_was_open`. secret: `the_vault_knows_which_question_is_open`, `the_vault_knows_how_long_a_question_goes_on`. `the_reader_knows_when_the_user_pauses` (`src/ingress.rs`, with a real terminal). terminal: `ssh_rest_of_a_password_goes_nowhere`, `ssh_password_for_a_server_is_not_for_the_next`, `ssh_password_typed_on_the_return_is_not_for_the_next`. |
| C16 | terminal: `ssh_test_logs_in`. |
| C17 | command: `a_command_gives_its_output_and_status` (with `dash` and `bash`, the cancels, also of `cat /dev/zero`, the stand-in `ps`), `a_script_in_two_pieces_runs_once_and_whole`, `four_commands_run_at_a_time`, `a_command_never_logs_in_by_itself`, `a_killed_connection_logs_in_no_more`, `one_channel_is_for_file_transfer`, `a_command_that_is_ended_on_the_server_ends_nothing_else`, `a_cancelled_command_starts_nothing_more`, `a_missing_socket_ends_the_connection`, `output_starts_after_the_line_with_the_mark`, `a_server_that_answers_no_command`, `a_shell_that_fails_is_of_no_use`, `a_word_is_quoted_for_the_shell`. `a_slow_login_is_asked_once_more`, `a_login_without_an_answer_is_known_after_a_save`. **Without a test:** a first command that can not be started, and the line `NAME: commands give no usable answer`. |
| Test | Beside the checks: `a_test_ends_with_what_it_is_about` (Stop, leaving the page, a change of the settings, the double click, a key that is held, the line `Testing NAME…`), `a_result_survives_a_save`. |
| Regression | connect: `the_ssh_config_does_not_change_a_connection`. Stage 05's checks run in the same suite. |

### The password login with a real server

`ssh_password_login` is ignored in ordinary runs: a server must run as
root to look at passwords, and it needs an account with a password. It
was run on Linux with a made-up account: a wrong password, the right
one, the remembered one, Forget and Cancel were all as expected. The
Linux job on GitHub has a new step that creates such an account and
runs the test.

### Planted faults

The faults were planted behind an environment variable in one build.
That build is not in the repository. Before the reviews 43 faults were
planted, and 42 were noticed by a test. All 24 of the list under
[Acceptance and checks](#acceptance-and-checks) were planted, and each
made at least one test fail. Two details:

- With "the other stream allowed to decide after the server answered",
  the table test `the_other_stream_only_makes_a_failure_on_the_way_final`
  fails, not the case with the real jump host. There `ssh`'s own last
  line does not name `UNKNOWN port 65535` once the server answered.
- "The server answered looked for in the kept 8 KiB" is caught by the
  same test.

The others were planted when the stage was built. Twelve of them are
listed under "Added when the stage was built" in the same section. Which
test failed was recorded for one of them only: the protection of ede's
memory left out is caught by the terminal test in a run as an ordinary
user.

For the fixes after the reviews the implementer planted 40 faults in
all, one at a time. Every one was noticed by a test. Which they were is
not recorded here; the faults that the tests
are written for are listed under "Added after the reviews" in the same
section. One entry of the first 24 no longer describes a fault: the
name in the Changed key dialog is from `ssh -G` now.

One fault of the 43 was **not** noticed by any test: leaving out the
overwriting of the input thread's own read buffer. It is a local buffer
of a thread, and nothing outside can look at it.

### Other versions of ssh

Run by the implementer on this Linux machine with the final code.
OpenSSH was built from the signed source packages and put in the place
of the system's `ssh`, `sshd` and `ssh-keygen`.

- **10.2p1.** The 259 unit tests for ssh, questions, clipboard and
  ingress pass, as root and as an ordinary user. So do the ssh terminal
  tests, and `ssh_password_login` with a real account.
- **8.5p1**, the oldest version that ede accepts. It was built without
  OpenSSL, so it has fewer ciphers. 257 of the same 259 tests pass, as
  root and as an ordinary user. So do the ssh terminal tests, and
  `ssh_password_login`. Two tests fail:
  - `the_first_place_that_sets_a_value_wins` uses a cipher
    (`aes128-cbc`) which that build does not have.
  - `the_ssh_config_can_be_in_a_folder_with_a_blank` uses a folder with
    `#` in its name. `ssh` 8.5 takes `#` for the start of a comment
    also between quotes. So it does not read a user's ssh config that
    lies in such a folder. Tried; 9.6 and 10.2 read it. **Left as it
    is:** it needs a home folder with `#` in its name together with
    `ssh` 8.5.

### Another shell on the server

Run by the implementer on this Linux machine, as root.

- **bash 3.2.57** as the server's `sh`, built from the signed source.
  It is the `sh` of macOS. All 14 tests of `ssh::command` pass.

### A Mac

- **RT's MacBook Pro** (macOS 27.2.1, 10 cores, OpenSSH 10.5p1, `sh` is
  bash 3.2.57), at commit `345eac0`, with `ulimit -Sn 256` and a home
  folder made for the run. All 1,990 tests that a plain run starts there:
  1,989 pass. The ssh unit tests also ran 10 times alone, and
  `a_command_gives_its_output_and_status` 20 times.
- One test failed: `retained_closed_snapshots_keep_aggregate_metadata_reservations`
  (`tests/document.rs`), which this stage does not touch. It opens files
  until a limit on memory is reached. With 10 tests at a time and 256
  open files in all, there are no files left before that. It fails in
  the same way on Linux with these two numbers, and passes there with 3
  tests at a time. **Left as it is.**
- **GitHub's Mac** (macOS 26, 3 cores) runs all of it for each push.
  There `a_command_gives_its_output_and_status` never ended, and the job
  reached its 20 minutes without a word. The `yes` of that macOS writes
  over its own arguments, so the test did not find it in the list of
  processes, and never cancelled it. ede was not at fault. The test uses
  `cat /dev/zero` now. A command that does not end now fails its test
  after the usual limit, with a list of what runs.

### Regression

On Linux all 2,010 tests pass, in a run as root and, for the ssh unit
tests and the ssh terminal tests, in a run as an ordinary user. Clippy is
clean for Linux and for `aarch64-apple-darwin`, where it only checks
types.

With the final code, the ssh terminal tests ran 12 times and the ssh unit
tests 6 times beside six busy loops, without a failure.

### Not run

- `ssh_password_login` on macOS. It is for
  [stage 12](12_final_checks.md).
- The X11 clipboard of the whole program on a real Linux desktop after
  a password was remembered. It is the live check L9 of
  [stage 12](12_final_checks.md#live-scenarios).
- A real OpenSSH other than 8.5p1, 9.6p1, 10.2p1 and 10.5p1: the
  versions between these.
- The parts marked "Without a test" in the table above.
- The live checks L8 to L10 of stage 12 in real terminals against real
  servers.
