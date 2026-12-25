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
    -o ForwardX11=no -o PermitLocalCommand=no -o EscapeChar=none
    -o LogLevel=DEBUG1 [-o StdinNull=no -o ForkAfterAuthentication=no]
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
- `SOCKET` is a file in the same folder, named by 8 random hexadecimal
  digits.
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
    sent `): they are never shown and never decide.
  - ede reads both pipes all the time, so that `ssh` never waits for it.
  - One kind of message of `ssh`'s own still goes to standard error: a
    fault in its command line, which it finds before it opens `LOG`. ede
    writes that command line itself, so this shows a fault in ede or an
    `ssh` that lacks an option. When `ssh` ends with nothing on its own
    stream, the result is Other and the last line of the other stream is
    shown.
  - Tested with OpenSSH 9.6 in fourteen cases, directly and through a
    jump host: a banner and the jump host's messages arrived only on the
    second stream, `ssh`'s own messages (the changed-key warning, a
    refusal, a bad option, an unknown host name) only on the first.
- **Logged in** means: ede sent the SFTP greeting (`SSH_FXP_INIT`,
  version 3) and the server's answer (`SSH_FXP_VERSION`) arrived. The full
  SFTP client is stage 07; this stage sends only the greeting.
- A login attempt is ended by ede when 120 seconds pass without progress
  while no question is open. `ConnectTimeout 15` from stage 05 limits the
  time to reach the server.
- **Ending.** ede first ends the commands in flight (below), then closes
  the pipe to `ssh`; `ssh` exits by itself. ede waits 2 seconds, sends
  `SIGTERM`, waits 1 second, sends `SIGKILL`.
- **When ede dies** (crash or `kill -9`), every pipe closes with it. `ssh`
  exits by itself, and so do the commands, because of the form below.
  Measured with a command in flight: the command on the server was gone
  within 0.5 seconds and both `ssh` processes within 1.5. No login
  outlives ede.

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
  exec 3<&0
  COMMAND 3<&- </dev/null &
  p=$!
  ( cat <&3 >/dev/null 2>&1
    c=$(ps -A -o pid= -o ppid= 2>/dev/null |
        awk -v p="$p" '$2 == p { print $1 }')
    kill "$p" $c 2>/dev/null ) &
  w=$!
  wait "$p"; s=$?
  kill "$w" 2>/dev/null
  exit "$s"
  }
  ```

  - The braces make `sh` read the whole script before it runs any of it,
    so nothing of the script is left in the input for `cat`.
  - `cat` waits for the input to end. That happens when ede closes it,
    when ede dies and when the connection is lost. The command is then
    ended with `SIGTERM`, and with it the programs it started itself (a
    `grep` under a `find`), which `ps` names. On a server whose `ps` does
    not answer in this form, only the command is ended, and a program it
    started finishes what it was doing.
  - A `COMMAND` of several steps is written as `( STEPS; exec LAST )`, so
    that the process ede ends is the last program and not a shell around
    it.
  - When the command ends by itself, its status is the script's status,
    and the waiting part is ended.
- **Output.** ede ignores everything before the line that is exactly
  `MARK`. Text that a server's start-up files print (a greeting in
  `.bashrc`, for example) can so never be taken for a command's result.
  Whether the login allows commands is decided once, by the first command
  of a Connection (the `echo` probe): no mark within 10 seconds, or exit
  status 1 or 255 without a mark, means "commands are not allowed" for
  this Connection, with the diagnostic `NAME: commands give no usable
  answer` in the first case. (Status 255 is what a server gives that
  allows one channel only, `MaxSessions 1`: file transfer has it.) A later command that gives no mark in 10 seconds is
  ended and has failed, by itself: it changes nothing about the
  Connection, and whoever asked for it treats it as no answer. The same
  holds for a later command that ends with status 255 (the server had no
  free channel, or the command's shell was ended).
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

1. Turns off crash dumps for itself.
2. Connects to the socket and sends the token, the value of
   `SSH_ASKPASS_PROMPT` (empty, `confirm` or `none`) and the question.
3. Waits for the answer. An answer is printed to standard output with a
   line break and the helper exits with status 0. A refusal, a closed
   socket or any error exits with status 1 and prints nothing.

Frames on the socket: `u32` length (big-endian, at most 16 KiB) then the
bytes. Request: token, prompt kind, question. Reply: one byte (`0` answer,
`1` no), then the answer.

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
| 2 | Prompt kind `confirm` | The text with `[Yes] [No]` |
| 3 | Starts with `(`, then text without a blank that holds an `@`, then `) `, and the rest is `Password:` or `Password: ` | Password |
| 4 | Starts the same way, any other rest | Other question |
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
the text as the server's and remembers nothing.

**When a question is shown.** At once, over whatever is on screen, when the
login attempt was asked by the user. For any other attempt (stage 08) ede
answers a password question from what it remembers, when the rules
[below](#remembered-until-ede-closes) allow it, and refuses every other
question; the attempt then ends as "needs you", and
stage 08 shows that. ede never answers the new-server question by itself.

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
each indented by two blanks and without control characters. ede does not
say who wrote them, because it can not always tell: a server's heading
for its own question arrives among `ssh`'s lines, and a banner or a jump
host's `ssh` on the other stream.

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
- At most 1,024 bytes. ede keeps the text in the locked memory area and
  nowhere else of its own: not in the undo history, the clipboard, a file
  or a message. The keys pass through the terminal library's input buffer
  on the way, and a paste arrives as a string; ede overwrites the string
  with zeros as soon as it is copied into the area, and can not do the
  same for the library's buffer, which the next input overwrites.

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

- **What.** The answer to a Password question (rows 3 and 8 of the table),
  when the box was ticked and `ssh` then logged in. Nothing else: no
  passphrase, no one-time code.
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
- **Wiped** when ede quits, when the user disconnects the target (stages
  08 and 11), when the server refuses it, and with **Forget** below. Wiping
  overwrites the bytes with zeros in a way the compiler can not remove.
- **Forget.** While a password is remembered for a target, its Settings
  page shows `Remembered until ede closes: password  [Forget]` above the
  Server heading. An ssh config host's page shows it too.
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

ede keeps the last 8 KiB of each of the [two streams](#how-ede-connects),
as lines; a line ends with a line feed, and a carriage return before it is
dropped. Set-aside lines are not kept and do not count toward the 8 KiB.
What ede needs to know of a whole attempt it notes **when the line
arrives**, so that no amount of later text can push it out: that the
server answered, that a key was newly accepted, and that `ssh` warned of
a changed key. `ssh`'s reason is
shown with ede's own sentence; ede never hides it.

- A sign fits a line when the line **contains** it (`ssh` puts the host or
  its own name in front of most messages).
- **Only `ssh`'s own lines decide.** The result is taken from the
  **last** of them that is not empty and not set aside, after `ssh` has
  ended. A banner can hold any text, and it never arrives on this stream.
  The one text of a server that does is the heading of a question it asks
  after its key was checked; it comes before `ssh`'s reason, which is why
  the last line decides and no earlier one. The two exceptions are in the
  table: Changed key also needs the kept line right before the last, and
  Bad options shows that line.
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
| The user chose Cancel or No | Cancelled | `Login to NAME cancelled` |
| The first bytes from the server are not an SFTP answer (a length over 256 KiB, or another type than `SSH_FXP_VERSION`) | Garbled start | `NAME prints text when a program logs in, which breaks file transfer. Look for a line that prints in a start-up file on the server, such as .bashrc. It began with: TEXT` (the first 60 bytes, without control characters) |
| Last line `Host key verification failed.`, and the kept line right before it starts with `Host key for ` and ends with ` has changed and you have requested strict checking.` | Changed key | The [dialog below](#a-changed-server-key) |
| `Host key verification failed.` otherwise | Not trusted | `ssh does not trust NAME:` and its line (for example `No ED25519 host key is known for web1 and you have requested strict checking.`) |
| `Permission denied`, `Too many authentication failures`, `Authentication failed` | Refused | `NAME refused the login:` and its line |
| `terminating,` | Bad options | `ssh refused the options:` and the kept line before the last, which names the option |
| `subsystem request failed` | No file transfer | `NAME does not offer file transfer (SFTP), which ede needs.` |
| `Could not resolve hostname`, `Connection refused`, `timed out`, `No route to host`, `Network is unreachable`, `Connection reset`, `Connection closed`, `kex_exchange_identification`, `Timeout, server`, `Broken pipe`, `stdio forwarding failed`, the 120 second limit | Unreachable | `Could not reach NAME:` and its line |
| Anything else | Other | `ssh stopped:` and its last line, or `ssh stopped without a message (status N)` |

Changed key, Not trusted, Refused, Bad options, No file transfer, Garbled
start and Cancelled are **final**: stage 08 never retries them by itself.
Unreachable is the only result it retries. Other is retried only when the
attempt was not asked by the user.

### Results on the way

When the way to the server failed, there are three results. `JUMP` is
what `ssh -G` reports as `proxyjump` for the target; with a proxy command
in its place the last sentence reads `Check the ProxyCommand of NAME.`

| Last line of the other stream | Result | Shown |
| --- | --- | --- |
| Fits a sign of the Refused row | Refused on the way, **final** | `ssh could not log in on the way to NAME. The way there said:`, the line indented, and `To see ssh's own words, test the jump host itself (JUMP) in Settings > SSH.` |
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
(stage 08). Its reason, for the status line, is the last line of either
stream that arrived after the login and fits a sign of the Unreachable
row, else `the connection ended`.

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

- **Only `ssh`'s own last words.** The dialog is built from the end of
  `ssh`'s own stream and from nothing else. `ssh` ends this case with a
  fixed run of lines: `Offending KIND key in FILE:LINE`, on some builds
  two more (`remove with:` and an `ssh-keygen -f … -R …` line, each after
  blanks), then `Host key for HOST has changed and you have requested
  strict checking.` and `Host key verification failed.` Text that a
  server managed to put on this stream comes before that run and can not
  stand inside it.
- **Whose key.** `HOST` is taken from the `Host key for` line: the server
  as `ssh` names it, which is its `HostKeyAlias` when it has one and
  `[host]:port` for another port than 22. The sentence reads `The key
  that identifies HOST …`.
- **The command.** When the two kept lines right before the `Host key
  for` line are, after their blanks, `remove with:` and a line that
  starts with `ssh-keygen -f `, and the line before them starts with
  `Offending `, the command is `ssh`'s own. When the kept line right
  before the `Host key for` line starts with `Offending ` and names
  `FILE:LINE`, ede builds `ssh-keygen -f 'FILE' -R 'HOST'`, each part
  quoted by the one quoting function of
  [stage 07](07_server_files.md). Otherwise the dialog shows no command.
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

- `src/ssh/connect.rs`: starting and ending `ssh`, the result table.
  `src/ssh/command.rs`: commands on the server, their script and mark. `src/ssh/ask.rs`: the socket, the frames, the helper's
  entry point. `src/ssh/secret.rs`: the memory area. `src/ssh/sftp.rs`: the
  greeting only.
- [`src/bin/ede.rs`](../../../src/bin/ede.rs) calls the helper's entry
  point first in `main`, before arguments are read, as it does for the
  syntax and clipboard helpers. With only one of the two variables set, or
  another number of arguments, ede starts normally.
- Threads: `ede-ssh` per Connection (owns the `ssh` process and its three
  pipes), `ede-ssh-ask` per Instance (the socket), started when first
  needed. They report to the editor through events, as `ede-open` does.
- `nix` gains the features `mman` and `socket`. The parent of a process
  on macOS is read with `libc::proc_pidinfo`. No new crate.
- `EDE_SSH_ASK` and `EDE_SSH_ASK_TOKEN` are removed from the environment of
  every other program ede starts.

## README

In the "SSH" section: how ede logs in (your `ssh`, your ssh-agent, your
`known_hosts`); the four dialogs; that a key's passphrase is never
remembered and ssh-agent is the way; the changed-key behaviour with the
three option combinations; Test; that the user's login shell on the server
is not used for ede's commands and that text printed by start-up files
breaks file transfer.

What "Remember until ede closes" protects, said plainly: the password is
not written to any file, is not swapped to disk, and is not in a crash
dump. On Linux other programs of the same user can not read ede's memory
after a password was remembered; on macOS they can. A program that runs as
the same user and can control the terminal or the keyboard is outside what
ede can defend against on either system.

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
| C3 | **Passphrase.** A key with a passphrase: the dialog appears without a box; a wrong passphrase brings the dialog again with ede's line `that passphrase did not open the key`; the right one logs in; a second Test asks again. Through a jump host that uses the same key, the question comes twice (once from each `ssh`) and the line is not shown. With the key in an ssh-agent started by the test, nothing is asked. |
| C4 | **Password** (stand-in, and `ssh_password_login` with a real server): the dialog, the box ticked; wrong then right; Cancel. |
| C5 | **Remembering.** After a login with the box ticked, a second attempt asks nothing. A remembered answer is given once per attempt: when the stand-in asks the same question twice, the second is not answered from memory and the answer is wiped. It is not given for another target (also not for a second target with the same host, user and port), another user, another port or another question text. It is not given in an attempt in which the stand-in first printed `Warning: Permanently added 'h' (ED25519) to the list of known hosts.`, or the `Failed to add the host` line, also when the stand-in asks in the same instant as it prints (a test hook holds the reading thread back until the question has arrived). **Jump host:** a password question asked by a helper two levels below the attempt's `ssh` has no box, is not remembered and is never answered from memory, also when its text is the same as a remembered one. Forget wipes; quitting wipes (the area is all zeros before exit, checked through a test hook). With `UserKnownHostsFile=/dev/null` the box is not offered. With locking refused (limit set to 0 in the test) the second line is shown and nothing is remembered. |
| C6 | **The password is nowhere else.** With a remembered password of a unique 24-byte string, the test searches every file under the profile, the config folder, ede's ssh folder and the test's temporary folder, plus the command line and environment of ede and of every `ssh` it started: no match. On Linux, a second process of the same user then fails to open `/proc/PID/mem` and `/proc/PID/environ` of ede (skipped with a printed reason when the test runs as root, who may always open them), and `/proc/PID/status` shows the process as not dumpable (a core file is not used as evidence: where one is written depends on the machine). On macOS `getrlimit` in a test hook shows the core limit at 0. |
| C7 | **Changed key.** After the server's host key is replaced: default options give the dialog with the `ssh-keygen -R` line and the result is final. With `HostKeyAlias myalias` and port 2222 the dialog names `myalias` and its command removes `myalias`. With a stand-in `ssh` that writes the warning without the `remove with:` lines (as stock OpenSSH does), the command is built from the `Offending` and `Host key for` lines, with a `'` in the file's path quoted. **Earlier text is not trusted:** a stand-in that writes a complete warning with a command of its own, then `No ED25519 host key is known for h and you have requested strict checking.` and `Host key verification failed.`, gives Not trusted and no command; one that writes a forged warning, then 16 KiB of other lines, then the genuine run of lines, gives the dialog with the genuine host and command. With the jump host's key replaced, the result is "Not trusted on the way" with the hint to test the jump host, no dialog, and Test on the jump host itself gives the dialog with the jump host's name. With `StrictHostKeyChecking=no` and a key, the login succeeds with the warning. With `StrictHostKeyChecking=no` and a password only (stand-in), the result is Refused with the "turned password login off" text. With `/dev/null` as well, the login succeeds with no warning. |
| C8 | **Results.** For each row of the result table, a real cause where one exists (closed port, unknown host name, a key the server does not know, a bad option, a server without the SFTP subsystem, a server that accepts the connection and stays silent past a shortened limit, an account whose start-up file prints a line before a non-internal file transfer program) and a stand-in otherwise, gives the result and the text of the table. **Set-aside lines:** a stand-in that writes `subsystem request failed on channel 0`, then `debug1: Exit status -1` and `Transferred: sent 1, received 1 bytes`, gives No file transfer; a bad option in the generated file, with `debug1:` lines between its two lines, shows the line that names the option. Lines that end with a carriage return and a line feed are recognized. **Jump host:** with a second fixture server as the jump, a jump that refuses the key gives "Refused on the way" and one whose host key was replaced gives "Not trusted on the way", both final and with the jump host's name from `ssh -G` in the hint; a jump that is down, and a server that is down behind a working jump, give Unreachable. A stand-in that adds `kex_exchange_identification: Connection closed by remote host` before the `UNKNOWN port 65535` line (as older versions do) gives the same results. **A jump host's banner:** a jump host whose banner is a complete changed-key warning with a command, in front of a listener that closes before it greets, gives "Not trusted on the way": no dialog, no command, and no line of the banner is called `ssh`'s. A jump host with the banner `Authorized users only.` in front of a listener that accepts and stays silent (with a short `ConnectTimeout`) gives Unreachable with `ssh`'s own `timed out` line. **Long output:** a stand-in that writes the greeting line, then 16 KiB of `debug1:` lines and 16 KiB of other lines, then `Connection closed by UNKNOWN port 65535`, with a banner on the other stream, still counts as answered (Unreachable; the banner decides nothing). **Banner:** a server whose banner holds a complete changed-key warning (`REMOTE HOST IDENTIFICATION HAS CHANGED`, an `Offending` line, `remove with:` and a command, `Host key verification failed.`) or `Permission denied`, and which then cuts the connection while a password is awaited, gives Unreachable, never Refused or Changed key, and no text of the banner is shown as a command; **the same through the jump host**. With a successful login after such a banner the result is Logged in. **Two streams:** in every case above the test asserts on which stream each line arrived, so that a version of `ssh` that mixes them fails the test. |
| C9 | **Attempts not asked by the user** (through the module's interface): a password question is answered from memory or refused; a new-server question is refused and the result is "needs you"; no dialog opens. |
| C10 | **Helper.** Started with one variable, or two arguments, ede runs normally. With both it prints exactly the answer and a line break, or nothing with status 1 on refusal, on a wrong token, and when the socket is gone. A frame over 16 KiB is refused. A second program connecting to the socket with a wrong token gets nothing. A program that the test starts itself, which is not a child of the attempt's `ssh`, gets nothing with the **right** token while a password is remembered. A helper two levels below the `ssh` (the stand-in starts a shell that starts it, as a jump host does) is answered. **Classes:** a table of question texts gives the dialog of each row, among them `(rt@web1) Password: `, `(rt@web1) Enter passphrase for key '/x': `, `(rt@web1) The authenticity of host 'a' can't be established. (yes/no)? `, `Please type 'yes' or 'no': ` and a text ending in `password: ` without `'s`; the server-made ones never give New server or Passphrase and are never remembered except the plain `Password:`. |
| C11 | **Jump host and plain paths.** With the profile in a folder whose path holds a blank, a target whose `ProxyJump` names a second ede target (a second fixture server) logs in: the generated file and the socket are in a folder without a blank, and the jump's own question (the stand-in asks for the jump host's password) appears as a dialog. The folder checks themselves are [stage 05](05_ssh_settings.md)'s C9. |
| C12 | **No leftovers.** After a normal quit with a Connection open, and after `kill -9` of ede, no `ssh` started by ede is alive 5 seconds later. The same with a command in flight on the server (`sleep 600` through the module's interface): after 5 seconds no `ssh` of ede is alive and the `sleep` is gone on the server. |
| C13 | **No terminal for ssh.** Run in the terminal test harness, so that ede has a terminal of its own: a stand-in `ssh` that opens `/dev/tty` fails to open it, and ede's screen is unchanged. The same stand-in started without `setsid` does open it (the test's own control). |
| C14 | **Not dumpable, still working.** On Linux, after a password is remembered, the X11 clipboard tests and the syntax helper still work. |
| C15 | **Dialogs.** Interface tests of each dialog: layout with the padding, wrapping at 60 columns, focus order, keys, `*` for typed text, the `ssh:` lines, sanitized control characters, the Notice closing when the helper is ended. |
| C16 | A terminal test: Settings, a target for the fixture server, Test, accept the new server, see both result lines. |
| C17 | **Commands.** A command's output and status arrive (`sh -c 'echo hi; exit 5'` gives `hi` and 5). Text printed before the mark (an account whose start-up file prints a line, and a stand-in) is not part of the output. Cancelling a `sleep 600` ends it on the server and its `ssh` within 2 seconds; cancelling `find . -exec sleep 600 ';'` leaves neither the `find` nor the `sleep`. With a stand-in `ps` that prints nothing, the `find` is still ended. A script sent in two pieces with a pause runs once and whole. With the Connection's `ssh` killed first, a command stops with status 255 and no second login happens (the server's log shows one login). A fifth command waits for one of four to end. **One channel only:** on a fixture server with `MaxSessions 1` the probe ends with status 255, Test reports that commands are not allowed, and the Connection stays logged in for 10 seconds of file transfer. A later command that ends with 255 (its shell killed on the server) fails by itself and the Connection stays. **Socket gone:** with `SOCKET` removed, the next command is not started and the Connection ends as a drop. Run with `dash` and with `bash` as the server's `sh`. |
| Regression | The commands of stage 05, and its checks C2, C4 and C8 again with a Connection open. C4 then has `ControlMaster auto` in the ssh config as well, which stage 05 left to this stage: `ssh -G` with the arguments of a Connection reports ede's `ControlMaster`, `ControlPath` and `ControlPersist`. |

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
  C8's banner case through the jump host fails (Changed key, with the
  banner's command).
- With the other stream never allowed to decide, C8's jump host cases
  fail (both become Unreachable and are retried).
- With a host or a command taken from the other stream, C8's case of a
  jump host's banner fails.
- With "the server answered" looked for in the kept 8 KiB, C8's long
  output case fails.
- With the set-aside lines allowed to decide, a stand-in that writes
  `subsystem request failed on channel 0` and then `debug1: Exit status
  -1` and `Transferred: sent 1, received 1 bytes` gives Other in place
  of No file transfer (a case of C8).
- With the Changed key row satisfied by any earlier line, C7's "earlier
  text" cases fail.
- With the host of the Changed key dialog taken from `ssh -G` of the
  target, C7's alias case fails.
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

## For later stages

- Stage 07 builds the SFTP client on the Connection's pipes and opens
  Connections from Open Remote.
- Stage 08 adds the retry schedule on top of the result table and the
  "needs you" result, and the Disconnect command that wipes.
- The warning kept for a Connection after a changed key is shown by stage
  07.

## Validation record

Status: pending. Design draft; no check has been run.
