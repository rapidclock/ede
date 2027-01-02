# 05 — SSH settings

Stage version `0.5.0-dev.5`. Base `feat/ssh-and-unlimited-tabs` with stage 04
merged. Implementation branch `stage/ssh_settings`. This stage touches the
code of stages 01 to 04 in one place: the removal of an Instance's folder
also removes [ede's ssh folder](#edes-ssh-folder).

## Outcome

Settings has a new section, **SSH**. It lists the hosts of the user's ssh
config and lets the user add targets of ede's own, set Global options for
every connection, and choose after how long a silent connection is dropped.
Options are checked by `ssh` itself, and its own words are shown when it
refuses one. Settings shows, for any target, the values that will be in
effect.

Nothing connects in this stage. ede runs `ssh -V` and `ssh -G`, which do not
open a connection. ede never writes to the user's ssh config.

## Terms

- **Target.** A server that ede can connect to, known by a name. It is
  either a host of the user's ssh config or a target stored by ede.
- **ssh config.** `~/.ssh/config` of the user and the files it includes,
  then `/etc/ssh/ssh_config`. The file is looked for in the home folder of
  the user's account record, as `ssh` does; `HOME` does not move it. Inside
  the file, `~` and a relative path on an `Include` line follow `HOME`,
  again as in `ssh`, and the account record when `HOME` is not set or
  empty. `~name` is the home folder of that user's account record. A
  user without an account record, or with a home folder there that is
  not an absolute path, has no user ssh config for ede: no hosts are
  listed, and the generated file has no part 2. ede does not look for
  `.ssh/config` in the folder it was started in.
- **ede target.** A target stored in ede's `config.toml`.
- **Global options.** ssh options that ede adds to every connection it
  makes. They are the weakest: a target's own value and the ssh config both
  win over them.

## Order of options

For every parameter `ssh` uses the first value it obtains. ede therefore
gives `ssh` a generated configuration file, `-F FILE`, in this order:

```text
Host buildbox                   1. every ede target, each in a block of its own
    HostName …
    Port …
    User …
    ServerAliveInterval …           (only when the target has its own drop time)
    ServerAliveCountMax 3
    KEY VALUE …
Host nas
    …
Host *
Include "/home/rt/.ssh/config"  2. the user's ssh config, if the file exists
Host *
Include "/etc/ssh/ssh_config"   3. the system's ssh config, if the file exists
Host *                          4. Global options, then ede's defaults
    KEY VALUE …
    ServerAliveInterval 15          (from the general drop time)
    ServerAliveCountMax 3
    ConnectTimeout 15
```

- `ssh`'s built-in defaults come last, as always.
- For a login through a jump host the Global options also have
  `ConnectTimeout 0`, unless the user has one there
  ([stage 06](06_logging_in.md#from-the-final-checks)).
- A target's options are written in the alphabetical order of their keys,
  the values of one key in the order they were entered.
- **Every ede target is in every file**, not only the one being connected
  to. A target's block applies only to its own name, so the others change
  nothing for it. They are there for jump hosts: for `ProxyJump bastion`,
  `ssh` starts a second `ssh` for `bastion` and gives it the same file, and
  when `bastion` is an ede target its Host, Port, User and options must be
  found there.
- That second `ssh` is started by `ssh`, not by ede. The target blocks, the
  ssh config and the Global options apply to it; the `-o` options
  [below](#options-ede-sets-itself) do not. A shared connection that the
  user's ssh config sets up for a jump host (`ControlMaster`,
  `ControlPersist`) therefore works as in a terminal, and can stay open
  after ede has quit.
- A parameter that may be given several times adds up across the four
  places, as in any ssh config; `IdentityFile` is the common case.
- **Values are written as typed**, as `KEY VALUE` on one line, with no
  quoting or escaping by ede. What `ssh` makes of quotes, `#` and blanks
  in a value is what it would make of the same line in an ssh config.
- **The two `Include` paths** are written in double quotes, which is what
  lets a path hold blanks. A path that holds `*`, `?`, `[`, `"`, `\`,
  `%`, `$` or a line break can not be written so that every supported
  `ssh` reads it as one file (a backslash is taken twice, once by the
  quotes and once as a pattern; `\"` inside quotes is not understood by
  the oldest supported versions; `%` and `$` are refused because versions
  of `ssh` differ in whether they give them a meaning in `Include`). ede
  then writes no file and says `ssh cannot include PATH: its name holds a
  character with a special meaning. ede needs a plain path to your ssh
  config.` Values in effect shows this in place of the values. Settings
  can still be saved; the options are then not checked
  ([Checking](#checking-with-ssh)).
- `ssh` treats everything under `-F` as a user's file. Two things follow
  for `/etc/ssh/ssh_config`, and the README names both: a relative
  `Include` inside it is looked up under `~/.ssh` and not under
  `/etc/ssh` (absolute paths, which the systems ede was tested with use,
  are unaffected); and the file and what it includes must not be writable
  by others, or `ssh` stops with `Bad owner or permissions`, which ede
  shows as it shows every refusal of `ssh`.
- Options that ede needs to control are given on the command line with
  `-o`, where nothing can override them ([below](#options-ede-sets-itself)).
- The user and the port of a typed address (`ssh://user@server:port/…`,
  stage 07) are given with `-l` and `-p` and so win over every file.
- The file is written to [ede's ssh folder](#edes-ssh-folder) with mode
  0600, under a name of `c` and 8 random hexadecimal digits, just before
  `ssh` is started, and removed afterwards. Verified with OpenSSH 9.6: a
  target's `Port` wins over the ssh config's; the ssh config's
  `ServerAliveInterval` wins over the general one; `IdentityFile` lists both.

### When ssh reads its configuration twice

`ssh` reads the configuration a second time when the user's ssh config
turns on `CanonicalizeHostname` or has a `Match final` block. Values of a
`Match final` block, and of a `Host` block that matches only the full host
name found by canonicalization, are obtained in that second reading. A
plain `Host *` block of ede's at the end would be read in the first, and
so would win over them, which is against the order above.

- ede first writes the whole file with part 4 under `Host *` and asks
  `ssh -G` with it for the name in question. `ssh` runs at
  `LogLevel=DEBUG1` ([below](#options-ede-sets-itself)). When its
  messages hold a line that starts with `debug1: ` and ends with
  `re-parsing configuration`, the answer is dropped, the file is written
  again with part 4 under `Match final all`, and `ssh -G` is asked a
  second time. There is no run for the test alone: the first question is
  the test. It uses the whole file because a Global option can be the
  cause itself (`CanonicalizeHostname yes`).
- Five Global options stay under `Host *` in both cases:
  `CanonicalizeHostname`, `CanonicalDomains`, `CanonicalizeFallbackLocal`,
  `CanonicalizeMaxDots` and `CanonicalizePermittedCNAMEs`. `ssh` uses
  them between its two readings, so under `Match final all` they would do
  nothing. Tested with OpenSSH 9.6: placed so, a Global
  `CanonicalizeHostname yes` takes effect, a user's `CanonicalizeHostname
  no` for the host still wins over it, and a user's `Match canonical`
  block wins over the other Global options.
- The file is tested for the target's name. A jump host's `ssh` reads the
  same file for another name; where the two differ in whether `ssh` reads
  twice, a Global option can win over a `Match final` block of the user,
  or lose to a plain block, for the jump host only. This is a known
  limit, named in the README: Global options are meant for the targets
  ede connects to.
- `Match final all` is not used unconditionally, because it makes `ssh`
  read twice by itself, and a `Match canonical` block of the user would
  then apply where it does not in a terminal.
- The second run (about 10 ms) happens only for a name for which `ssh`
  reads twice. Both runs share the one limit of 5 seconds of
  [Checking](#checking-with-ssh), which before a save is the limit of
  the whole check; when it passes, the question has no answer.

### ede's ssh folder

Generated files, and from [stage 06](06_logging_in.md) the sockets of
connections, live in one folder per Instance. Two things limit where it can
be:

- **Its path must be plain.** `ssh` puts the path of the generated file
  into the command line of a jump host's `ssh` without quoting it. A blank
  in the path cuts it in two (seen with a profile under `Application
  Support`: `Can't open user config file …/Application`). So the folder's
  full path may hold only letters, digits, `/`, `.`, `_` and `-`.
- **It must be short.** A socket's path may be 104 bytes on macOS and 108
  on Linux, and `ssh` adds 17 characters of its own. ede allows 80 bytes
  for the longest path in the folder, which leaves 71 for the folder.

Rules:

- The folder is the first of these that meets both limits:
  `<profile>/instances/<instance id>/s`, `$XDG_RUNTIME_DIR/ede-XXXXXXXX`,
  `/tmp/ede-UID-XXXXXXXX`, where `XXXXXXXX` is the start of the Instance id
  and `UID` the user's number. The first has room only in a profile whose
  path has at most 26 bytes. `$XDG_RUNTIME_DIR` counts only when it is an
  absolute path. The last is under `/tmp` and not under `$TMPDIR`, which
  is too long on a Mac.
- It is created with mode 0700 when SSH is first used. A folder outside
  the profile must be new (`mkdir` fails if it exists; ede then tries the
  name with one more digit of the id, up to 8 names). The folder `s`
  inside the profile may be there already when it passes the checks of
  the next sentence, because only the user can enter the profile. Before
  every use ede checks, without following links, that it is a folder,
  owned by the user, with mode 0700.
- **The folder can disappear while ede runs.** `$XDG_RUNTIME_DIR` is
  removed when the user's last login ends, which can happen while ede
  lives on in tmux, and `/tmp` is cleaned by age. When the folder is gone
  or fails its checks, ede makes a new one by the same rules for
  everything it starts from then on. A Connection whose socket went with
  the old folder still has its `ssh`, but no command can reach it. ede
  sees that from the socket itself: before every command it checks,
  without following links, that the Connection's socket is there and is a
  socket of the user. When it is not, the Connection ends as a drop
  (stage 08), and the login that follows uses the new folder. A command's
  exit status is never taken as a sign of this; a server can refuse a
  command for reasons of its own.
- When the folder is outside the profile, its path is written to
  `instances/<instance id>/ssh-folder` (mode 0600) once the folder is
  made. When that can not be written, the folder is removed again and
  there is none: nobody would find it after a crash.
  `maintenance::remove_instance` and the sweep of [stage
  01](01_working_files.md) remove the folder named there under the same
  checks, and only when its name has the form above and starts with this
  Instance's id. They remove `s` inside the profile too. This is the one
  place where ede keeps files of its own outside the profile. They are
  the generated files and sockets, never file contents.
- When the Instance ends, ede first ends every `ssh` that it still runs
  and makes no folder and no file from then on, so that the folder can be
  removed for good.
- When no folder fits, ede says `No place for ede's ssh files: the paths
  are too long or hold blanks. Set XDG_RUNTIME_DIR to a short folder with
  a plain name.` When a place fits and the folder can not be made, it
  says `No place for ede's ssh files: ` and the system's reason. Values
  in effect shows the text in place of the values. Settings can still be
  saved; the options are then not checked
  ([Checking](#checking-with-ssh)).

## The Settings section

The sidebar gains **SSH** between Remote and Keyboard Shortcuts (compact
label `SSH`). While it is selected its pages are listed under it, as
Remote's are: **Targets**, **Global Options**, **Connection**. The section
shares the draft, **Save**, **Discard**, **Reload** and **Restore Defaults**
with the other sections.

- The title names the page and then the settings file as the other
  sections do (`User config`), with `*` while the draft has changes.
- With one section more, the sidebar needs 64 columns and 10 lines, one
  line more than before. Below that Settings uses its compact layout.
- A page that was opened from a row of another page (a target, More
  options, Values in effect, All values) has `[Back]` in place of
  `[Reload]` and `[Restore Defaults]`, and no selector of pages in the
  compact layout. Escape, `[Back]`, and Left on a row without a `[ - ]`
  to go to, return to the row that opened it.
- Home and End go to the first and the last row of a page, however long
  its list is.
- After Reload, Discard or Save, the page of a target stays open while a
  target of that name exists; otherwise Targets is shown. The cursor
  stays on its target, which is found by its name, or on its option,
  which is found by its key and value on the same page. When that
  target or option is gone, the cursor keeps its place in the list
  where a row is still there, and goes to the first row otherwise.
- In a Settings that can not change the settings file, the pages are
  shown without `[ + ]`, `[ - ]` and `[Add ede options for this host]`,
  and no row opens a field. An empty list of options reads `No options`.
- When `ssh` can not be used, every SSH page starts with a red line that
  says why ([Checking](#checking-with-ssh)).

### Targets

```text
┌ Settings · SSH › Targets · User config ──────────────────────────────────────────────────────────┐
│[Editor]             │Targets stored by ede                                                       │
│[Highlighting]       │> + <                                                                       │
│[Clipboard]          │[ - ] buildbox      rt@buildbox.lan                                        ›│
│[Recovery]           │[ - ] nas           admin@192.168.1.20:2222                                ›│
│[Remote]             │Hosts from your ssh config                                                  │
│[SSH]                │      web1          rt@web1.example.com                                    ›│
│  Targets            │      db-staging    deploy@10.0.4.17:2222                                  ›│
│  Global Options     │      backup        backup.example.net                                     ›│
│  Connection         │                                                                            │
│[Keyboard Shortcuts] │                                                                            │
│                     │                                                                            │
│[Reload] [Restore Defaults]                                                [Save] [Discard] [Exit]│
└──────────────────────────────────────────────────────────────────────────────────────────────────┘
```

The pictures of this document are taken from the program at 100 columns,
with fewer empty lines. The focus is on the first row, which shows as
`> + <` or as `>` before a label. The section and the page that are shown
are marked in the sidebar by their color, and by `>…<` while the focus is
on them.

- **ede targets** come first, in the order of the file, under the green
  `[ + ]`. `[ + ]` asks for a name on its row (`[Add] [Cancel]`, as the
  domain lists do) and opens the new target's page with the cursor on
  Host. A target's red `[ - ]`, or Delete, asks `[Delete] [Cancel]` on the
  same row.
- **Hosts from your ssh config** are listed below, in the order `ssh` reads
  them. They have no `[ - ]`. Until the file was read the heading is
  followed by the dim line `Reading ~/.ssh/config…`, and when there are
  no hosts by `No hosts found in ~/.ssh/config`. The file is read on a
  thread of its own, each time Settings shows newly loaded, saved or
  discarded settings.
- When the hosts arrive, the cursor stays on its row. The hosts, the red
  line about `ssh` and the values in effect arrive while a page is
  shown. A click that is being made then does nothing when what arrived
  changed the rows of the page, the name of a host, or a heading, note
  or red text wider than 32 columns, which can take more than one line.
  Otherwise the click counts. It never lands on another row.
- The text after a name is `[user@]host[:port]` as the entry itself gives
  them: an ede target's fields, or the `User`, `HostName` and `Port` written
  in that host's own `Host` block. Parts that are not written are left out.
  It is a reminder, not the values in effect.
- An ede target with the name of an ssh config host is listed once, among
  the ede targets, with `· also in ssh config` after its text. Its options
  come first and the ssh config's follow, by the order above. The two
  names are the same only in the same letters, capitals included, because
  that is how `ssh` matches a `Host` line.
- Enter or a click on a row opens that target's page.

**Reading host names from the ssh config.** ede lists a host for every
pattern on a `Host` line that has no `*`, `?` or leading `!`, in
`~/.ssh/config` and the files it pulls in with `Include` (relative paths
are under `~/.ssh`, `~` and wildcards work, at most 16 levels deep, as
`ssh` does). `Match` blocks give no names. Keywords are matched without
regard to case, and `Host=name` and quotes are understood. A file
that is missing or unreadable, or that is no ordinary file, gives no
names and no error. A file that includes itself is not read again inside
itself. A name that breaks the Name rule of a target's page (below) is
left out: such a host can not be used through ede. A name on several
`Host` lines is listed once, at its first place, and the first `User`,
`HostName` and `Port` of its blocks count. At most 1,000 hosts, 1,000
files and 1 MiB per file are read. Nothing else in the file is
interpreted by ede; every question about values goes to `ssh -G`.

### A target's page

```text
┌ Settings · SSH › Targets › buildbox · User config ───────────────────────────────────────────────┐
│[Editor]             │Server                                                                      │
│[Highlighting]       │>Name                      buildbox                                         │
│[Clipboard]          │ Host                      buildbox.lan                                     │
│[Recovery]           │ Port                      (not set)                                        │
│[Remote]             │ User                      rt                                               │
│[SSH]                │Keys and identity                                                           │
│  Targets            │ Key file                  ~/.ssh/id_ed25519                                │
│  Global Options     │ Jump host                 (not set)                                        │
│  Connection         │ UserKnownHostsFile        (not set)                                        │
│[Keyboard Shortcuts] │ StrictHostKeyChecking     (not set)                                        │
│                     │Algorithms                                                                  │
│                     │ Ciphers                   (not set)                                        │
│                     │ KexAlgorithms             (not set)                                        │
│                     │ HostKeyAlgorithms         (not set)                                        │
│                     │ MACs                      (not set)                                        │
│                     │ PubkeyAcceptedAlgorithms  (not set)                                        │
│                     │Connection                                                                  │
│                     │ Drop a silent connection after (s)  (not set)                              │
│                     │Other                                                                       │
│                     │ More options (1) ›                                                         │
│                     │ Values in effect ›                                                         │
│                     │                                                                            │
│[Back]                                                                     [Save] [Discard] [Exit]│
└──────────────────────────────────────────────────────────────────────────────────────────────────┘
```

| Row | Stored as | Rules |
| --- | --- | --- |
| Name | `name` | Required. 1 to 64 characters from ASCII letters, digits, `.`, `_` and `-`; does not start with `-` or `.`. Unique among ede targets, ignoring case; a second one is refused with `NAME is already listed`. It is what the user picks in Open Remote and what `ssh` is given as the host. |
| Host | `host` → `HostName` | Optional. A host name or address of 1 to 255 characters. Without it the name is the host, or the ssh config's `HostName` for that name applies. Same characters as Name plus `:` for IPv6; does not start with `-`. An IPv6 address is typed and written without brackets. |
| Port | `port` → `Port` | Optional, 1 to 65,535. Without it the ssh config's `Port` for that name applies, and without that port 22. So the row says `(not set)`, as the other rows do. |
| User | `user` → `User` | Optional. 1 to 64 characters from ASCII letters, digits, `.`, `_`, `-`, `@` and `+`; does not start with `-`. Any other user name can be set in the ssh config, which ede leaves to `ssh`. |
| Key file | `IdentityFile` | A path; `~` is allowed. One value here; more can be added under More options. |
| Jump host | `ProxyJump` | As `ssh` takes it. |
| UserKnownHostsFile, StrictHostKeyChecking, Ciphers, KexAlgorithms, HostKeyAlgorithms, MACs, PubkeyAcceptedAlgorithms | The option of that name | As `ssh` takes them. |
| Drop a silent connection after (s) | `drop_silent_after_seconds` | Optional, 5 to 3,600 ([Connection](#connection)). |
| More options (N) › | `options` | A list page of key and value rows ([below](#option-rows)). |
| Values in effect › | not stored | [Below](#values-in-effect). |

- Enter on a row edits it in place with `[Save] [Cancel]`, as the domain
  lists do. An empty value means "not set" and removes the key. On a page
  narrower than 70 columns the two buttons are on the line below the
  field.
- A value that breaks a rule stays in its field, with the reason in red
  under the row. The rows below move down by the lines of the reason,
  on the screen and for a click.
- A value is at most 1,024 bytes and has no line break or NUL.
- The page of an ssh config host that has no ede target shows the dim line
  `From your ssh config. ede does not change that file.`, then only
  **Values in effect ›** and the button `[Add ede options for this host]`,
  which creates an ede target of that name with nothing else set and opens
  its page with the cursor on Host.
- `[Back]`, or Escape, returns to Targets.

### Option rows

**More options** of a target and the **Global Options** page are lists of
ssh options. Global Options starts with the line `Used for every SSH
connection unless the target or your ssh config sets the option`.

```text
│ Used for every SSH connection unless the target or your ssh config sets the│
│ option                                                                     │
│[ + ]                                                                       │
│[ - ] AddKeysToAgent            yes                                         │
│[ - ] IdentityFile              ~/.ssh/id_work                              │
│[ - ] IdentityFile              ~/.ssh/id_ed25519                           │
```

- `[ + ]` opens a row with two fields, `Key` and `Value`, and
  `[Add] [Cancel]`. Tab moves between the fields, and so does a click on
  the other one. Enter in `Key` while `Value` is empty goes to `Value`.
  Enter on a row edits it with `[Save] [Cancel]`, starting in `Value`;
  `[ - ]` or Delete asks `[Delete] [Cancel]`.
- A key is an ssh option name: an ASCII letter followed by letters and
  digits, at most 64. It is stored as typed and compared without regard
  to case. Another key is refused with `The key is an ssh option: a
  letter, then letters and digits`.
- A value is required (`Enter a value`), is at most 1,024 bytes (`A value
  has at most 1,024 bytes`) and is one line (`A value is one line of
  text`). It is kept as typed, blanks included.
- The list is in the alphabetical order of the keys, without regard to
  case. The values of one key stay in the order they were entered.
- The same key may appear more than once only for the options that `ssh`
  adds up: `IdentityFile`, `CertificateFile`, `SendEnv`. Another repeated
  key is refused with `KEY is already set`. (`SetEnv` does not add up:
  `ssh` uses the first line only, so several variables go on one line.)
- A key that has its own row on the target's page is shown there, not under
  More options, whichever way it was entered. Typed under More options,
  it is taken, and Settings' message line says where it went, with the
  label of that row: `Ciphers has a row of its own on the target's page`.
  When that row has a value already, the key is refused with `KEY is
  already set`. Of `IdentityFile` the first value is the Key file row and
  the others are listed under More options.
- Refused keys, with the text shown under the row:

  | Key | Text |
  | --- | --- |
  | `Host`, `Match`, `Include` | `KEY is not an option. Add a target instead.` |
  | `HostName`, `Port`, `User` in a target | `Use the Host row of the target.`, and so for `Port` and `User`. |
  | `ServerAliveInterval`, `ServerAliveCountMax` | `Use "Drop a silent connection after" instead.` |
  | Any option of [the next section](#options-ede-sets-itself) | `ede sets KEY itself for its connections.` |

- At most 64 values per list (`At most 64 options`), where a target's
  list holds the values of its own rows too, and 256 ede targets (`At
  most 256 targets`).

### Connection

```text
│Dropped connections                                                         │
│>Drop a silent connection after (s)  45 (default)   5–3,600                 │
│ ede asks the server for a sign of life and drops the connection when none  │
│ arrives in this time. Your ssh config and a target's own value come first. │
```

- **Drop a silent connection after (s)**: 5 to 3,600, default 45. Stored as
  `drop_silent_after_seconds`. The range after the value is shown only
  where the row has room for it.
- ede gives `ssh` the time as `ServerAliveInterval` = the seconds divided
  by 3, rounded up, and `ServerAliveCountMax` = 3. 45 s is 15 and 3.
- The general value goes last in the generated file, so an ssh config that
  sets either option wins for the hosts it applies to. A target's own value
  goes first and wins over everything.
- The dim text is part of the page. It is two lines at this width and
  more on a narrower page.

### Values in effect

Opened from a target's page. ede writes the generated file for the draft as
it stands, saved or not, and runs `ssh -F FILE -G NAME` with the `-o`
options of the next section.

```text
┌ Settings · SSH › Targets › web1 › Values in effect · User config ────────────────────────────────┐
│[Editor]             │What ssh will use for web1                                                  │
│[Highlighting]       │>Host                      web1.example.com                                 │
│[Clipboard]          │ Port                      22                                               │
│[Recovery]           │ User                      rt                                               │
│[Remote]             │ Key files                 ~/.ssh/id_ed25519, ~/.ssh/id_work                │
│[SSH]                │ Jump host                 none                                             │
│  Targets            │ UserKnownHostsFile        /home/rt/.ssh/known_hosts /home/rt/.ssh/known_ho…│
│  Global Options     │ StrictHostKeyChecking     ask                                              │
│  Connection         │ Ciphers                   chacha20-poly1305@openssh.com,aes128-ctr,aes192-…│
│[Keyboard Shortcuts] │ KexAlgorithms             sntrup761x25519-sha512@openssh.com,curve25519-sh…│
│                     │ HostKeyAlgorithms         ssh-ed25519-cert-v01@openssh.com,ecdsa-sha2-nist…│
│                     │ MACs                      umac-64-etm@openssh.com,umac-128-etm@openssh.com…│
│                     │ PubkeyAcceptedAlgorithms  ssh-ed25519-cert-v01@openssh.com,ecdsa-sha2-nist…│
│                     │ Drop a silent connection after  100 s (ServerAliveInterval 20 × 5)         │
│                     │ All values (84) ›                                                          │
│                     │                                                                            │
│[Back]                                                                     [Save] [Discard] [Exit]│
```

- The rows are read from `ssh -G`'s output (`hostname`, `port`, `user`,
  `identityfile`, `proxyjump`, and so on). Several values of one key are
  joined with `, `. Where `ssh -G` prints `true` or `false` the row reads
  `yes` or `no`, and a key without a value reads `none`. `ssh` writes a
  path with `~` or in full, depending on the option and its version. The
  drop time is `serveraliveinterval` times `serveralivecountmax`; when
  the interval is 0 it reads `never (ServerAliveInterval 0)`, and when
  the count is 0 `never (ServerAliveCountMax 0)`.
- A value too long for the row ends with `…`. **All values (N) ›** lists
  every line `ssh -G` printed, sorted by key, read-only, scrolling. There
  the keys are in small letters and the values are `ssh`'s own words.
- The page is read-only. While `ssh` runs it shows the dim line `Asking
  ssh…`, and the focus is on `[Back]`. `ssh -G` is given 5 seconds and
  runs off the interface thread; past that the page shows `ssh did not
  answer in 5 seconds`. Leaving the page ends an `ssh` that still runs.
- When `ssh` refuses the configuration the page shows, in red and in
  place of the rows, the target and the row that the message is about
  and then `ssh`'s words ([Checking](#checking-with-ssh)): `nas ·
  Ciphers: ssh: Bad SSH2 cipher spec 'rot13'.`
- When `ssh` can not be asked, the page shows why in the same place: the
  line about a missing or old `ssh`, the path that can not be included,
  or that there is no place for ede's ssh files.

## Options ede sets itself

These are passed with `-o` on every `ssh` that ede starts for a connection,
so that neither a target nor an ssh config changes them. Stage 06 adds the
ones that concern the shared connection.

| Option | Value | Why |
| --- | --- | --- |
| `RemoteCommand` | `none` | A `RemoteCommand` in the ssh config would replace the file transfer program. |
| `RequestTTY` | `no` | ede's connections carry data, not a terminal. |
| `ClearAllForwardings` | `yes` | Port forwarding is not part of 0.5.0. |
| `ForwardX11` | `no` | Same. |
| `ForwardAgent` | `no` | Nothing that ede runs on a server logs in from there. With `yes` from an ssh config, whoever controls the server could use the keys in the user's agent for as long as ede is connected. OpenSSH's own `sftp` and `scp` give `ssh` the same option. |
| `PermitLocalCommand` | `no` | Nothing should run on this computer as a side effect. |
| `EscapeChar` | `none` | The data must pass unchanged. |
| `LogLevel` | `DEBUG1` | ede recognizes `ssh`'s messages, and one line of this level tells it that the server answered. With `-E`, `ssh` writes them to a pipe of ede's and not to its standard error ([stage 06](06_logging_in.md#how-ede-connects)). |
| `LogVerbose` | `none` | With a pattern from an ssh config `ssh` would write in front of each message where in its source it comes from, and ede would recognize none of them. |
| `StdinNull` | `no` | With `yes` from an ssh config `ssh` would not read what ede sends. Given only to OpenSSH 8.7 and newer, which is where the option exists. |
| `ForkAfterAuthentication` | `no` | With `yes` `ssh` would leave ede's control after the login. Same versions. |
| `ControlMaster`, `ControlPath`, `ControlPersist` | Stage 06 | ede uses a private shared connection of its own. |

They are also the keys the option rows refuse, together with
`LocalForward`, `RemoteForward`, `DynamicForward`, `Tunnel`, `TunnelDevice`,
`LocalCommand` and `SessionType`.

`BatchMode`, `PreferredAuthentications`, `NumberOfPasswordPrompts` and every
other option are the user's to set.

## Checking with ssh

- **Finding ssh.** ede runs the `ssh` found on `PATH`. `ssh -V` is run
  when the SSH section, Open Remote or a connection first needs it, with
  the limit of 5 seconds. An answer that ede can use is kept for the
  Instance. A missing or unusable `ssh` is looked for again each time it
  is needed, so that an `ssh` installed meanwhile is found without a
  restart. OpenSSH 8.5 or newer is required:
  stage 06 needs `SSH_ASKPASS_REQUIRE` (8.4), and needs questions that a
  server wrote to be marked as such, which `ssh` does from 8.5 by putting
  `(user@host)` in front of them.
  - No `ssh`: the SSH pages show `ssh was not found on this computer.
    Install OpenSSH to connect to servers.` in red above their rows.
    Settings can still be edited and saved; options are not checked, and
    the note `SSH options were not checked: ssh was not found` is shown.
  - Older than 8.5, or not OpenSSH: `OpenSSH 8.5 or newer is needed. Found:
    VERSION LINE`. Same handling; the note is `SSH options were not
    checked: ` and that sentence.
  - An `ssh` that does not start or does not answer `-V`: `ssh did not
    start: REASON` or `ssh did not answer in 5 seconds`. Same handling.
- **On Save.** Before the draft is written, ede asks `ssh -G` about each
  ede target that the draft adds or changes against the settings in
  effect, and about the name `ede-check.invalid`, which matches no
  target, when Global options or the general drop time changed. A target
  that the draft deletes is not asked about. At most 4 names are asked at
  a time. The whole check has one limit of 5 seconds, for all names
  together. Every question uses the whole generated file of the draft.
  - Exit status 0: accepted.
  - Otherwise nothing is saved, and the first refusal ends the check.
    `ssh` names the line of the generated file (`FILE: line 7: Bad
    configuration option: foo`, `FILE line 7: Bad SSH2 cipher spec 'x'.`,
    `FILE line 7: unsupported option "maybe".`). ede maps the line to its
    row and shows the text after the line number in red under that row,
    as in `ssh: Bad configuration option: foo`. Settings' message line
    names the place as well: `buildbox · Ciphers: ssh: Bad SSH2 cipher
    spec 'x'.`, or `Global Options · KEY: ssh: …`. The status line reads
    `Settings error`.
  - Settings opens the page with that row and puts the cursor on it,
    from whatever section the user saved: the target's page, More
    options, Global Options or Connection. On Targets the text is under
    the target's row. It stays under the row until the user changes the
    SSH settings.
  - Every target is in every file, so the line can belong to another
    target than the one that was asked about. The message then names the
    target that the line belongs to, and its page opens.
  - A message without a line of ede's own (for example one about the
    user's ssh config) is shown under the Name row of the target that
    was asked about, with the file and line `ssh` gave: `ssh:
    /home/rt/.ssh/config line 2: Bad SSH2 cipher spec 'x'.` When it was
    the question for the Global options, it is in the message line only.
    When `ssh` says nothing, the text is `ssh: refused the configuration
    without saying why`.
  - The 5 seconds are over: every `ssh` that still runs is ended with
    everything it started, and a name that was not asked by then is not
    asked. The draft **is** saved, and the note `SSH options of NAME
    were not checked: ssh did not answer in 5 seconds` is shown. It
    names what has no answer: the Global options as `Global Options`,
    then the targets in the order of the file, joined with `, `. At
    most three are named, and the others are counted: `SSH options of
    t0, t1, t2 and 9 more were not checked: ssh did not answer in 5
    seconds`. A slow name lookup or a `Match exec` of the user's ssh
    config must not make Settings impossible to save; a wrong option then
    shows at the first login, with `ssh`'s own words.
  - `ssh` can not be asked, because there is [no place for ede's ssh
    files](#edes-ssh-folder), a path to an ssh config [can not be
    included](#order-of-options), or `ssh` did not start: the draft is
    saved, with the note `SSH options were not checked: ` and the reason.
  - A note is shown in Settings' message line, and in the window's
    message line after Save and Exit.
  - While `ssh` is asked, the save can be cancelled as any save can.
    Nothing is written then, and the `ssh` processes are ended.
- A settings file that is loaded (at start or on Reload) is not run through
  `ssh`. Its SSH part is checked only for the rules of this document
  (names, lengths, refused keys, ranges). A file that breaks them is
  rejected as any invalid settings file is today, with a diagnostic that
  names the key, as in `ssh.targets.a.port: expected an integer from 1 to
  65,535`.
- `ssh -G` evaluates the user's ssh config, including any `Match exec` in
  it, as every `ssh` command does. ede adds nothing that runs a program.
  For a name for which `ssh` reads its configuration twice ede asks
  twice, so a `Match exec` runs once more than for one `ssh` in a
  terminal.
- Every `ssh` runs in a process group of its own. When its time is up,
  when nobody waits for its answer any more, or when ede ends, the whole
  group is ended, a program of a `Match exec` included. At most 1 MiB of
  each of its two outputs is kept.

## Settings file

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
IdentityFile = "~/.ssh/id_ed25519"
ProxyJump = "bastion"
```

- Everything is optional. An option's value is a string, or an array of
  strings for the options that add up.
- The rows with their own label on a target's page (Key file, Jump host and
  the others) are stored in the target's `options` under the ssh name.
- Saving keeps unrelated TOML and comments, as today
  ([`src/settings/file.rs`](../../../src/settings/file.rs)). The 64 KiB
  limit of the file stays.
- In `[ssh.options]` and a target's `options` a key is given once,
  whatever its letters. The list of `targets` may also be written inline.
- **Restore Defaults** removes Global options and the general drop time
  from the draft. It keeps the ede targets: they are the user's own list,
  not settings with a default. Restore Defaults asks nothing in ede, so
  there is no confirmation to say it in. When there are targets,
  Settings' message line reads `Targets stored by ede are kept.`
- ede 0.4.x rejects a `config.toml` with an `[ssh]` table as it rejects any
  unknown key: it shows `Settings error`, runs with every setting at its
  default, and leaves the file as it is. The README says so.

## Code

- A new module [`src/ssh.rs`](../../../src/ssh.rs) with `src/ssh/`:
  `hosts.rs` (host names from the ssh config), `options.rs` (targets,
  option rules, the text of the generated file), `folder.rs` (ede's ssh
  folder, the only part that writes), `probe.rs` (`ssh -V`, `ssh -G`
  with a time limit, mapping of messages). `Ssh` in `ssh.rs` ties them
  together: `found`, `hosts`, `ask` for one name and `check` for a save.
  No type of the module depends on the interface. `Sources` names the
  program, the two ssh configs and the home folder; `Sources::of` makes
  it from the account record and `HOME`.
- Unit tests are in `mod tests` of the file whose code they test, as
  `AGENTS.md` asks: those of `Ssh` in `src/ssh.rs`, those of the pages
  in `src/app/settings_ui/ssh.rs`.
- Settings values in a new `src/settings/ssh.rs`, read and written through
  `file.rs`. The check before a save runs on the thread of the save, in
  `src/settings/service.rs`. The general drop time is a `Scalar` like the
  other numbers.
- Pages in a new `src/app/settings_ui/ssh.rs` beside `shortcuts.rs`, and
  their layout and drawing in `src/ui/ssh.rs`. `Section` in
  [`src/app/settings_ui.rs`](../../../src/app/settings_ui.rs) gains `Ssh`.
  The hosts, the state of `ssh` and the values in effect are asked on
  threads of their own, and `AppState::poll_ssh` takes the answers in.
  `LayoutSnapshot::signature` in `src/ui.rs` holds the reason under an
  open field, so that the layout is made anew when the reason moves the
  rows.
- `ssh` is run with `std::process::Command`: arguments as a list, never
  through a shell; stdin from `/dev/null`; the environment as ede's own;
  a process group of its own. The host name is the last argument and is
  never allowed to start with `-`; it is checked once more just before
  `ssh` is started. `--` is not relied on.
- `ssh::folder::remove` is called by `maintenance::remove_instance` and
  by the sweep in
  [`maintenance.rs`](../../../src/recovery/catalog/registry/maintenance.rs).

## README

A section "SSH" under configuration: the three pages, the order of options
with the four places, the drop time, the options ede sets itself, that ede
reads `~/.ssh/config` and never writes it, the TOML keys with ranges, and
the note about 0.4.x. It also says that the ssh config is the one in the
home folder of the account, also when `HOME` names another folder, and
that `~` on an `Include` line follows `HOME`; that Settings refuses
`ServerAliveInterval` and `ServerAliveCountMax`, `Host`, `Match` and
`Include`, and in a target `HostName`, `Port` and `User`; and that a
command on a `Match exec` line of the ssh config runs when ede asks
`ssh`, before a save and for Values in effect.

Its limits, each in a sentence: OpenSSH 8.5 or newer
on this computer; a path to the ssh config must not hold `*`, `?`, `[`,
`"`, a backslash, `%` or `$`; `/etc/ssh/ssh_config` and what it includes
are read as the user's files (relative `Include`, not writable by
others); Global options are meant for the targets ede connects to and can
rank differently for a jump host whose entry makes `ssh` read its
configuration twice; the list of hosts leaves out patterns, names that a
target could not have, and everything after the first 1,000.

## Acceptance and checks

Tests that run `ssh` use the system's OpenSSH and are skipped with a
printed reason where none is installed; CI installs it, and with `CI` set
such a test fails instead of being skipped. Tests point ede at a test
ssh config, a test home folder and a stand-in for `ssh` through a
parameter of `src/ssh/` (`Sources`), not through `HOME` or `PATH`.

| Check | Criterion |
| --- | --- |
| C1 | **Host names.** A table of ssh config texts gives the expected names: several patterns on one line, wildcards and negations left out, `Host=a`, quoted names, keyword case, comments, `Match` blocks skipped, `Include` with a relative path, a wildcard, `~`, a missing file, a loop and 17 levels; the 1,000 host, 1,000 file and 1 MiB caps. **No account record:** without one, and with a home folder there that is empty or relative, there is no user ssh config, no host is listed and the generated file has no `Include` for it. |
| C2 | **Order.** For a matrix of one parameter set in each subset of the four places (target, user's ssh config, system config, Global), `ssh -G` on the generated file reports the value of the first place in order. Run for `Port`, `Ciphers`, `StrictHostKeyChecking` and `ServerAliveInterval`. For `IdentityFile` it reports every value, in order. **Read twice:** with a user's ssh config that has `Match final all` setting `ServerAliveInterval 60`, and with one that sets `CanonicalizeHostname yes` and gives the value in a `Host` block for the full name, `ssh -G` reports the user's value and not the Global one, and the generated file's part 4 starts with `Match final all`; with neither, it starts with `Host *` and a `Match canonical` block of the user stays without effect. **Jump host:** the file generated for a target holds the block of a second ede target, and `ssh -G` for that second name on the same file reports its Host, Port and User. **Include paths:** a home folder whose path holds a blank is included (its hosts' values are reported); one with a `*`, a `"`, a backslash, a `%` or a `$` gives the refusal. With a Global `CanonicalizeHostname yes` and a user's `Match canonical` block, the user's value wins (part 4 is under `Match final all`), the generated file holds the Global `CanonicalizeHostname` under `Host *`, and a user's `CanonicalizeHostname no` for the host is what `ssh -G` reports. |
| C3 | **Drop time.** General 45 s gives interval 15 and count 3; 5 s gives 2 and 3; a target's 20 s gives 7 and 3 in the target's block and wins over an ssh config that sets 60 and 5; with the ssh config setting only the interval to 20, Values in effect shows `60 s (ServerAliveInterval 20 × 3)`. |
| C4 | **Options ede sets itself.** With `RemoteCommand`, `RequestTTY force`, `LocalForward`, `RemoteForward`, `DynamicForward`, `ForwardX11 yes`, `ForwardAgent yes`, `PermitLocalCommand yes`, `LocalCommand`, `EscapeChar ~`, `LogLevel QUIET` and `LogVerbose *:*:*` in the ssh config, `ssh -G` with ede's arguments reports ede's values; from OpenSSH 8.7 also with `StdinNull yes` and `ForkAfterAuthentication yes`. `ControlMaster auto` in the ssh config is checked in [stage 06](06_logging_in.md#acceptance-and-checks), which gives `ssh` the three `Control` arguments; this stage opens no Connection and has no socket. |
| C5 | **Rules of rows.** Each rule of the target page and of option rows is a unit test: name characters and uniqueness, leading `-`, port range, value length and line breaks, repeated keys, each refused key with its text, the caps. |
| C6 | **ssh's refusals.** A bad key, a bad cipher list and a bad `StrictHostKeyChecking` value in a target, and a bad key in Global options, each refuse Save, show `ssh`'s words under the right row, and leave `config.toml` untouched. Fixing the row saves. |
| C7 | **No ssh, old ssh.** With `PATH` holding no `ssh`, and with stand-ins that report `OpenSSH_7.9` and `OpenSSH_8.4`, the pages show the two messages, Save works and shows the note. An `ssh` that appears later is found without a restart. A stand-in that reports 8.5 is accepted and is not given `StdinNull` or `ForkAfterAuthentication`; one that reports 8.7 is given both. A stand-in that sleeps on `-G` lets Save finish after 5 seconds with the "not checked" note and leaves no process behind. With 12 changed targets and that stand-in the check ends after 5 seconds and before 10, 4 processes were started, and the note names three targets and `9 more`. A save that waits for `ssh` can be cancelled: nothing is written and the process is ended. |
| C8 | **The ssh config is never written.** With the test ssh config and its included file read-only and their bytes, sizes and modification times recorded: after adding, editing and deleting targets, saving, opening Values in effect for an ede target and an ssh config host, and `[Add ede options for this host]`, all are unchanged. A unit test over `src/ssh/` finds no call that opens a path for writing except in ede's ssh folder. |
| C9 | **Generated files and their folder.** Files are in ede's ssh folder, mode 0600, and gone after each `ssh -G`. Each candidate folder is chosen when the ones before it are too long or not plain (profile paths of 26, 27, 40, 90 and 200 bytes, of which only the first has the folder inside, and short ones with a blank or another character that is not plain); mode 0700; an existing folder of another owner, a link and a folder with mode 0755 are refused; `ssh-folder` names an outside folder, and the sweep removes it after a killed Instance and removes nothing whose name has another form. With the folder removed while ede runs, the next `ssh -G` works from a new folder. A value with a line break can not reach a file (refused before). A value with `#`, quotes and blanks is in the file byte for byte as typed, and `ssh -G` reports for it what it reports for the same line in an ssh config. |
| C10 | **Settings file.** Round trip of every field; comments and unrelated tables kept; a file with a refused key, a duplicate target name or a port of 0 is rejected with a diagnostic naming the key; Restore Defaults keeps targets and says so; ede 0.4.0 rejects a file with `[ssh]` and leaves it as it is (tried with the real `0.4.0` program; the repository holds no 0.4.0 settings reader to test against). |
| C11 | **Pages.** Interface tests on the Settings state and drawn rows: sidebar with SSH and its three pages, compact layout, Targets with both lists and the empty case, the target page's rows and in-place edit, More options, Global Options, Connection with its two lines, Values in effect with `Asking ssh…`, a refusal and a timeout (a stand-in `ssh` that sleeps), All values, focus order and Back; a refusal after Save under its row; a read-only Settings; a page narrower than 70 columns with the buttons below the field. The tests keep a layout as the program does (`runtime::reconcile_layout`), so a click goes to the rows as they are placed. A click that is being made while hosts arrive opens nothing when the names of the hosts changed, and opens its row when they did not. After a reload the cursor is on its option and on its target. With 1,000 hosts, End goes to the last and Home to the first row. A click on the page's name in the sidebar closes a `[Delete] [Cancel]` question and deletes nothing. |
| C12 | A terminal test: open Settings, add a target, set Host, Port and Key file, Save, quit, relaunch: the target is listed and `config.toml` holds it. |
| Regression | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, also for `aarch64-apple-darwin`, `cargo test --workspace --locked` with `ulimit -Sn 256`, the ignored tmux tests as CI runs them. |

Mutation checks:

- With the target's block moved after the `Include` lines, C2 fails.
- With part 4 always written under `Host *`, C2's read-twice cases fail.
- With only the connecting target's block written, C2's jump host case
  fails.
- With the plain-path rule of the ssh folder removed, C9's blank case
  fails.
- With the first run made on parts 1 to 3 only, C2's Global
  `CanonicalizeHostname` case fails.
- With the `-o RemoteCommand=none` argument removed, C4 fails.
- With the check for a line break in a value removed, C9 fails.
- With the leading `-` rule for names removed, C5 fails, and a test shows
  that `-oProxyCommand=…` as a name never reaches `ssh` as an option.

Added when the stage was built:

- With the second run left out (the first answer counted), C2's
  read-twice cases fail.
- With no check before a save, C6 fails.
- With the ssh folder left behind when an Instance ends, C9 fails.
- With a save that can not be cancelled while `ssh` is asked, C7 fails.
- With the targets dropped by Restore Defaults, C10 fails.
- With the refused row not shown, C6 fails.
- With the "not checked" note not shown, C7 fails.
- With a question that goes on after its page is left, C11 fails.
- With old values shown again for a changed draft, C11 fails.
- With a refusal kept after an edit, C6 fails.
- With changes allowed in a read-only Settings, C11 fails.
- With a host listed twice, C11 fails.
- With a call that could write in the code that reads the ssh config,
  C8 fails.

Added after the reviews:

- With the names of the hosts not compared when hosts arrive, C11 fails.
- With the cursor kept by its place after a reload, C11 fails.
- With the reason under an open field left out of the layout's
  signature, C11 fails.
- With the question left open after a click in the sidebar, C11 fails.
- With the ssh folder not closed at quit, C7 fails.

## Implementation notes and amendments

Each item says what the first text of this stage said, what is built, and
why. All of them are choices or findings of the implementation. **The user
has not seen them.**

One approved rule of the [overview](overview.md#approved-rules) is left as
it stands and named here for the user: "`ssh` itself checks them before
they are saved." The first text of this stage already saved without a
check when there is no usable `ssh` and when `ssh` does not answer in 5
seconds (decision 18). The build adds two cases of the same kind, below
under Checking. No other approved rule and no decision of the user is
touched.

### The generated file and the second reading

- **No run for the test alone.** The first text ran `ssh -v -G` on the
  file as a probe, and then asked the question in a further run. The
  first question is now the test: `ssh` runs at `LogLevel=DEBUG1` anyway,
  and its messages say whether it read twice. A second run is made only
  then. This saves a run of `ssh`, and a `Match exec`, for every name for
  which `ssh` reads once.
- **One limit for both runs.** The first text gave the probe 5 seconds of
  its own and wrote the file with `Host *` when it did not answer. Both
  runs now share the 5 seconds of the question, and a question that is
  not answered in time has no answer.
- **`~` on an `Include` line follows `HOME`.** The first text said that
  `HOME` is not consulted. That holds for the place of `~/.ssh/config`,
  which `ssh` takes from the account record. For `~` and relative paths
  on an `Include` line `ssh` uses `HOME`, so ede does the same, or the
  list of hosts would differ from what `ssh` reads.
- **Alphabetical order.** The first text did not say in which order a
  target's options are written and listed. They are kept sorted by key
  without regard to case.
- **A path that can not be included, and no place for the ssh folder,**
  do not "refuse SSH" as the first text said. Nothing connects in this
  stage. Values in effect shows the text, and a save goes through
  without a check.

### ede's ssh folder

- **Only short profiles have the folder inside.** The first text did not
  give the bound. `<profile>/instances/<instance id>/s` fits the 71 bytes
  only when the profile's path has at most 26 bytes. Most profiles
  therefore have the folder under `$XDG_RUNTIME_DIR` or `/tmp`.
- **An existing `s` inside the profile is used.** The first text asked
  for a new folder everywhere. Only the user can enter the profile, so a
  private folder `s` that is there is ede's own, for example after the
  folder was lost and made again. Outside the profile the folder must
  still be new.
- **The note is written after the folder.** The first text did not give
  the order. When `ssh-folder` can not be written the folder is removed
  again.
- **`$XDG_RUNTIME_DIR` must be absolute, and `/tmp` is not `$TMPDIR`.**
  The first text did not say so.
- **The end of the Instance.** The first text did not say what happens to
  an `ssh` that still runs. It is ended, and nothing is made in the
  folder afterwards.

### Rows and lists

- **A Host has at most 255 characters.** The first text gave no length.
- **`Use the Host row of the target.`** The first text had `Use the KEY
  row of the target.`, which for `HostName` names a row that does not
  exist.
- **A key with a row of its own, typed under More options, is taken.**
  The first text said only that it is shown on the target's page. The
  message line now says where it went. The implementer's list says that
  it "is not accepted there"; the code takes it, and refuses it only
  when the row has a value already.
- **Enter in `Key` with an empty `Value` goes to `Value`.** The first
  text had only Tab.
- **64 values, not 64 keys.** The first text said "64 options per list".
  The bound counts values, and a target's own rows count.
- **Exact letters against the ssh config.** The first text did not say
  how an ede target's name is compared with a host of the ssh config. It
  is the same host only in the same letters, as for `ssh`. Among ede
  targets a name is still unique without regard to case.
- **Hosts.** Reading stops after 1,000 files, and a file that includes
  itself is not read again inside itself. The first text had only the
  1,000 hosts, the 1 MiB and the 16 levels; files that include each
  other twice would be read 65,536 times.
- **A click and arriving hosts.** The first text did not say what a
  click does when the list of hosts arrives under it. It does nothing
  when the rows changed, and is never lost otherwise.

### Pages

- **The title** shows `User config` and the like, as the other sections
  do. The first pictures showed the path of the file.
- **The pictures** are now taken from the program. The first ones marked
  both the section and the page with `>…<`; only the focus is marked so.
  The note on Global Options is indented and wraps. `ssh` 9.6 prints
  `UserKnownHostsFile` with the full path.
- **64 columns and 10 lines** for the sidebar, where 9 lines were enough
  before this stage. The first text did not name the size.
- **Buttons below the field** on a page narrower than 70 columns. The
  first text had them on the row only.
- **The range of the drop time** is shown where it fits. The first
  picture showed it always.
- **Pages below a page** have `[Back]` in place of `[Reload]` and
  `[Restore Defaults]`, and no selector of pages in the compact layout.
  The first text showed this in a picture only.
- **yes and no.** `ssh -G` prints `true` and `false` for some options.
  The rows of Values in effect show `yes` and `no`; All values shows
  `ssh`'s words. The first text did not say so. `never
  (ServerAliveCountMax 0)` is new as well.
- **A refusal on Values in effect** names the target and the row before
  `ssh`'s words. The first text showed the message alone.
- **A Settings that can not write** shows the pages without the means to
  change them. The first text did not describe it.

### Checking

- **`ssh` is looked for again.** The first text ran `ssh -V` once and
  kept the answer. Only an answer that ede can use is kept, so an `ssh`
  that is installed while ede runs is found.
- **Saved without a check in two more cases:** when there is no place
  for ede's ssh files, and when a path to an ssh config can not be
  included. The first text did not say what a save does then. A check
  that can not be made must not make Settings impossible to save; this
  is the reasoning of the 5 seconds.
- **What is asked about.** New and changed targets, compared with the
  settings in effect; not deleted ones. The first text said "each ede
  target that the draft changed".
- **A refusal can name another target** than the one that was asked
  about, because every target is in every file. The first text did not
  foresee it.
- **After a refused save** the page of the refused row opens with the
  cursor on it, the message line names target and row, and the text
  stays under the row until the SSH settings change. The first text had
  the text under the row and "in the diagnostics".
- **A save can be cancelled** while `ssh` is asked. The first text did
  not say so.
- **Restore Defaults has no confirmation** in ede. The first text put
  `Targets stored by ede are kept.` into "the confirmation it already
  shows". It is in the message line, when there are targets.
- **ede 0.4.0**, tried with the real program: a settings file with
  `[ssh]` gives `Settings error`, every setting is at its default, and
  the file is not touched. The first text said "with a warning".

### Checks

- **C4** has no `ControlMaster auto`. ede gives `ssh` the three
  `Control` arguments from stage 06 on, and this stage has no socket.
  The case is now part of [stage 06](06_logging_in.md)'s repeat of C4.
- **C9** uses profile paths of 26 and 27 bytes too, the two sides of
  the bound.
- **C10** names the real `0.4.0` program. The repository has no 0.4.0
  settings reader among its test fixtures.
- **The mutation "probe on parts 1 to 3 only"** speaks of the first run
  now. Thirteen mutations were added.

### After the reviews

These items came from the two separate reviews and from Codex's review
([Validation record](#validation-record)). Here "the text" is this
document as it was compared with the code at `552dc3d`.

- **One limit for the whole check.** The text gave each name 5 seconds.
  With many changed targets a save could wait for minutes. The whole
  check before a save now has one limit of 5 seconds. A name that was
  not asked by then counts as not checked.
- **The note names at most three.** The text joined all names with
  `, `. The note now names three and counts the others, as in `t0, t1,
  t2 and 9 more`.
- **No account record, no user ssh config.** The text did not have the
  case. For a user without an account record, or with a relative home
  folder in it, the code at `552dc3d` would have read `.ssh/config` in
  the folder ede was started in. Such a user now has no user ssh config.
- **The reason under a field moves the rows.** The text said only that
  the reason is under the row. At `552dc3d` the rows moved in the
  drawing and not in the layout: the reason was drawn over the next
  row, and a click went to the old places, at every size. The layout's
  signature now holds the reason.
- **A click while something arrives.** The text spoke of the hosts and
  of rows that change. The rule now holds for the line about `ssh` and
  the values in effect too, and the click is also dropped when the name
  of a host changed or a text that can take more than one line.
- **The cursor after a reload.** The text did not say where the cursor
  is after Reload, Discard or Save. At `552dc3d` it kept its place in
  the list. It now stays on its target or option.
- **Home and End.** The text did not name the keys. They moved by as
  many rows as the general settings have, which is fewer than a long
  list of hosts. They now reach the first and the last row.
- **The tests are beside their code.** The text named
  `src/ssh/tests.rs` and `src/app/settings_ui/ssh/tests.rs`. `AGENTS.md`
  wants unit tests in the file of the code, so they are now `mod tests`
  of `src/ssh.rs` and `src/app/settings_ui/ssh.rs`.
- **README.** It gained the other refused keys, that a `Match exec`
  line of the ssh config runs when ede asks `ssh`, and where the ssh
  config is found and what `HOME` changes.
- **Checks.** C1, C7 and C11 name the new cases, and five mutations
  were added.
- **Left as it is: the table of a new target.** When the last target is
  deleted and another is added in one draft, the new target's table in
  `config.toml` takes the place of the old one's, with the comments
  that stood there. The first review found it. No comment is lost and
  no value is wrong, so the code was not changed.

### From the full review

[Stage 12](12_final_checks.md#from-the-full-review):

- **No server gets the user's ssh-agent.** With `ForwardAgent yes` in the ssh config the
  server could use the agent for as long as ede was connected, which can be for hours.
  The first text left the option to the user. But nothing that ede runs on a server can
  make use of it, and OpenSSH's own `sftp` and `scp` switch it off as well.
- **`LogVerbose` is ede's, too.** With a pattern in it, `ssh` writes `sshconnect.c:…` in
  front of its messages. Then ede did not see that a server's key had just been accepted,
  and gave that server the remembered password. It did not know the reasons of failed
  logins either.
- **No port is shown that nobody has set.** The row said `22 (default)`, also where the ssh
  config has another port for that name and the login goes there.

## Validation record

Status: implemented on `stage/ssh_settings` at `0.5.0-dev.5`, based on
`4fb7390` of `feat/ssh-and-unlimited-tabs`. This text was compared with
the code at `552dc3d`, and what the reviews changed at `245fc3d`.

The checks ran on Linux with OpenSSH_9.6p1 and `ulimit -Sn 256`. The
counts and the planted faults are the implementer's. For this record the
92 unit tests with `ssh` in their names were run again at `552dc3d`, and
all passed; at `245fc3d` the text was compared with the code and the
tests were read, not run again. The pictures were taken from a debug
build in tmux at 100 columns and 30 lines, with a made-up ssh config.
Nothing connected to a server: only `ssh -V` and `ssh -G` ran.

### Reviews

Three reviews were made after `552dc3d`. None had a blocking or a major
finding. What they changed is under [After the
reviews](#after-the-reviews).

- **First separate review, at `552dc3d`:** six minor findings. The
  limit of 5 seconds was for each name. A user without an account
  record got the ssh config of the folder ede was started in. The
  README did not say three things. The closing of the ssh folder at
  quit had no test. A doc comment was wrong. A new target's table takes
  the place of a deleted one's. The first five were corrected in
  `75f3569`; the last is left as it is. The review also ran `strace` on
  the real `ssh`: `ssh -G` with `ProxyCommand`, `KnownHostsCommand`,
  backticks and `$(…)` in values started no other program and opened no
  network connection. It tried stand-ins that hang, a settings file
  changed by another process, and 40 columns by 8 lines.
- **Second separate review, by another reviewer, at `1a1edb3`:** five
  minor findings. The reason under a refused value was drawn over the
  next row and clicks went to the old places; the reviewer saw it at
  40 by 8, and the implementer found it at every size. The rule for a
  user without an account record had no test of its own. A click was
  kept when only the names of the hosts changed. The cursor kept its
  place and not its target after a reload. A guard had no test: a click
  on the page's name in the sidebar closes an open `[Delete] [Cancel]`
  question. All five were corrected or tested in `25dac08`, `4c70f52`
  and `b6494d5`. The review tried with the real `ssh`: the hosts, the
  order of the four places and `Match final`, with a made-up ssh config
  bound over the account's folder; `kill -9` with the ssh folder in
  `/tmp`, which the next start removed while similar folders of others
  stayed; and a read-only Settings.
- **Codex's review of `1a1edb3`:** two findings, both real. Home and End
  did not reach the ends of a long list of hosts. The unit tests were
  not in the files of their code. Both were corrected in `245fc3d`.

### Tests for each check

"ssh" is `mod tests` of [`src/ssh.rs`](../../../src/ssh.rs), "pages" is
`mod tests` of
[`src/app/settings_ui/ssh.rs`](../../../src/app/settings_ui/ssh.rs),
"file" is the tests in [`src/settings/ssh.rs`](../../../src/settings/ssh.rs),
"terminal" is `tests/terminal.rs`. The other names are files of
`src/ssh/`. Tests of "ssh" and "pages" that need the real `ssh` are
skipped where there is none, and fail there when `CI` is set.

| Check | Tests, and what has none |
| --- | --- |
| C1 | `hosts.rs`: `hosts_are_the_patterns_for_one_name`, `included_files_are_read_in_place`, `includes_end_somewhere` (a file that includes itself, 17 levels, the 1,000 files), `lists_and_files_have_a_limit`, `what_is_no_file_gives_no_names`, `a_host_is_shown_with_what_its_entry_says`. ssh: `there_can_be_no_ssh_config`. |
| C2 | ssh, with the real `ssh`: `the_first_place_that_sets_a_value_wins` (all 16 subsets of the four places; in the fourth place the interval is that of the general drop time), `values_of_the_second_reading_win_over_global_options`, `a_global_option_can_ask_for_the_second_reading`, `a_jump_host_can_be_a_target`, `the_ssh_config_can_be_in_a_folder_with_a_blank`. With a stand-in: `the_file_for_a_target_has_all_targets`. `options.rs`: `the_file_holds_the_four_parts_in_order`, `global_options_wait_for_the_second_reading`, `a_path_with_a_special_meaning_is_not_included`. `probe.rs`: `a_second_reading_is_announced_by_ssh_itself`. **Without a test:** the value "in a `Host` block for the full name"; the test gives it in a `Match canonical host` block. That part 4 starts with `Match final all` or `Host *`, and that the Global `CanonicalizeHostname` is under `Host *`, is asserted on the text that `options.rs` makes for each place, not on the file of a run with the real `ssh`; those runs assert the values that `ssh` reports. |
| C3 | `the_drop_time_is_three_intervals` (`options.rs`), `a_targets_drop_time_wins_and_the_general_one_comes_last` (ssh), `values_in_effect_are_those_of_ssh` (pages: `60 s (ServerAliveInterval 20 × 3)`), `the_summary_puts_the_answer_of_ssh_in_words` and `the_connection_page_sets_the_general_drop_time` (pages). |
| C4 | `an_ssh_config_does_not_change_what_ede_sets` (ssh), `newer_options_are_for_newer_versions` (`options.rs`). `ControlMaster auto` waits for stage 06. |
| C5 | `options.rs`: `names_hosts_and_users_have_a_plain_form`, `a_port_is_a_number_from_1_to_65535`, `refused_keys_say_what_to_do_instead`, `a_value_is_one_line`, `only_options_that_add_up_have_several_values`, `a_value_is_replaced_whole_or_not_at_all`, `a_list_has_at_most_64_values`, `a_row_sets_the_first_value`. Pages: `a_name_is_used_once`, `the_number_of_targets_has_a_limit`, `a_refused_option_says_why_under_its_row`. ssh: `a_name_never_reaches_ssh_as_an_option`. |
| C6 | `a_refusal_of_ssh_leads_to_its_row` (ssh), `a_message_is_traced_to_its_row` (`probe.rs`), `a_refusal_names_its_row` (file), `a_refused_option_is_shown_under_its_row_and_not_saved` (pages: the three faults in a target and a bad key in Global options, the file untouched, and a save after the row is fixed), `a_check_of_many_targets_shares_the_work` (ssh). |
| C7 | ssh: `settings_can_be_saved_without_an_ssh`, `a_version_is_asked_for_once_and_gets_what_it_knows` (8.5 and 8.7, and an `ssh` that appears later), `an_ssh_that_does_not_answer_is_ended`, `quitting_ends_what_runs`. `probe.rs`: `versions_are_read_and_compared`, `an_unusable_ssh_is_named`, `a_program_that_takes_too_long_is_ended`, `a_program_left_behind_is_not_waited_for`, `long_output_does_not_hold_the_program_up`. Pages: `settings_are_saved_without_an_ssh_to_check_them`. `a_save_is_cancelled_while_ssh_is_asked` (`src/settings/service.rs`). The one limit: `many_targets_share_one_limit` (ssh: 12 targets and a stand-in that sleeps, the check ends in 5 to 10 seconds, 4 processes were started, the note names `t0, t1, t2 and 9 more`). Save in Settings with the sleeping stand-in: `an_ssh_that_does_not_answer_stops_nothing` (pages) presses Save, waits, and finds the note in the message line and the change in the file. **Without a test:** that no process is left after that Save in Settings. `an_ssh_that_does_not_answer_is_ended` shows it for the check of a save itself (`Ssh::check`). A note that names `Global Options` beside more than three targets. |
| C8 | `the_ssh_config_is_never_changed` and `only_the_ssh_folder_is_written_to` (ssh), `the_ssh_config_stays_as_it_is` (pages). |
| C9 | `folder.rs`: `the_folder_is_the_first_with_a_short_plain_path`, `a_path_that_is_not_plain_is_passed_over`, `only_a_new_folder_is_used_outside_the_profile`, `a_folder_that_was_lost_is_made_anew` (mode 0600, the file's name, a folder with mode 0755, 0710 or 0701, a link), `nothing_else_is_removed`, `a_closed_folder_is_not_created`. `an_ssh_folder_goes_with_its_instance` (`src/recovery/catalog/tests.rs`). ssh: `a_value_means_what_it_means_in_an_ssh_config`, `the_path_of_the_file_is_plain`; several tests of ssh end with no file left in the folder. The line break: `a_value_is_one_line` (`options.rs`), `a_broken_rule_is_named` (file). **Without a test:** an existing folder of another owner where the folder is made (it needs a second user; a folder that exists outside the profile is passed over whoever owns it, and the removal skips another owner's folder only in a run as root). After the folder is removed, the test writes the next file into a new folder; it does not run `ssh -G` on it. |
| C10 | File: `every_field_goes_around`, `a_change_leaves_the_rest_of_the_file`, `many_changes_at_once`, `other_forms_of_toml_can_be_edited`, `a_broken_rule_is_named`. Pages: `restoring_the_defaults_keeps_the_targets`. **Without a test:** ede 0.4.0 and a file with `[ssh]`. The implementer tried it with the real `0.4.0` program; it was not tried again for this record. |
| C11 | Pages: `ssh_has_three_pages_in_the_sidebar`, `a_narrow_pane_selects_the_pages_above_the_rows`, `targets_come_before_the_hosts_of_the_ssh_config`, `an_empty_list_of_hosts_is_named`, `a_target_is_added_and_edited_in_place`, `a_target_is_deleted_after_a_question`, `options_are_added_edited_and_deleted`, `an_option_with_a_row_of_its_own_is_shown_there`, `the_connection_page_sets_the_general_drop_time`, `values_in_effect_are_those_of_ssh`, `values_in_effect_include_what_is_not_saved_yet`, `values_that_ssh_did_not_give_are_explained`, `a_question_ends_with_its_page`, `a_host_of_the_ssh_config_becomes_a_target`, `tab_visits_the_row_the_buttons_and_the_sidebar`, `the_mouse_opens_edits_and_leaves`, `a_field_without_room_for_its_buttons_has_them_below`, `a_read_only_session_shows_the_pages`, `texts_are_wrapped_to_the_width`, `save_takes_the_open_field_in`, `a_page_stays_open_while_its_target_exists`, `hosts_that_come_in_keep_the_cursor_on_its_host`, `hosts_that_come_in_do_not_take_a_click` (with the real `ssh`), `a_text_moves_the_rows_when_it_can_take_more_lines`, `home_and_end_go_all_the_way`, `an_ssh_that_does_not_answer_stops_nothing` (Values in effect shows `ssh did not answer in 5 seconds` after a stand-in that sleeps). `a_page_stays_open_while_its_target_exists` also has the cursor on its option and target after a reload, and `a_target_is_deleted_after_a_question` the click in the sidebar. The tests keep their layout with `runtime::reconcile_layout`, as the program does. The sizes of the layouts are tested in `src/ui.rs` and `src/app/settings_ui.rs`. **Without a test:** a click that is being made while the line about `ssh` or the values in effect arrive. What is compared then is tested (`a_text_moves_the_rows_when_it_can_take_more_lines`); the click itself is tested for arriving hosts only. The cursor after Discard and Save; the test reloads. |
| C12 | `settings_ssh_target_is_there_after_a_restart` (terminal). It passed 20 of 20 runs beside 6 busy loops. |

### Planted faults

20 different faults were planted, one at a time, in one build that an
environment variable switched. That build is not in the repository. The
lists under [Acceptance and checks](#acceptance-and-checks) name 21
mutations, 8 and 13: "part 4 always under `Host *`" and "the second run
left out" are one fault in the build. 18 were caught at once. For two a
test was added, and both tests are in `552dc3d`.

| Fault | Tests that failed |
| --- | --- |
| The target's block after the `Include` lines | `options.rs`: `the_file_holds_the_four_parts_in_order`. ssh: `a_targets_drop_time_wins_and_the_general_one_comes_last`, `the_first_place_that_sets_a_value_wins`. |
| Part 4 always under `Host *` (no second run) | ssh: `a_global_option_can_ask_for_the_second_reading`, `values_of_the_second_reading_win_over_global_options`. |
| Only the connecting target's block written | Not caught at first: the test asked the function that builds the file, not the one that asks `ssh`. Added: `the_file_for_a_target_has_all_targets` (ssh). |
| The plain-path rule of the ssh folder removed | `folder.rs`: `a_path_that_is_not_plain_is_passed_over`. |
| The first run on parts 1 to 3 only | ssh: `a_global_option_can_ask_for_the_second_reading`, `values_of_the_second_reading_win_over_global_options`, `the_first_place_that_sets_a_value_wins`, `a_refusal_of_ssh_leads_to_its_row`, `the_ssh_config_is_never_changed`. Pages: `a_refused_option_is_shown_under_its_row_and_not_saved`. |
| `-o RemoteCommand=none` removed | `options.rs`: `newer_options_are_for_newer_versions`. ssh: `a_version_is_asked_for_once_and_gets_what_it_knows`, `an_ssh_config_does_not_change_what_ede_sets`. |
| The check for a line break in a value removed | `options.rs`: `a_value_is_one_line`, `a_row_sets_the_first_value`. File: `a_broken_rule_is_named`. |
| The leading `-` rule removed | `options.rs`: `names_hosts_and_users_have_a_plain_form`. `hosts.rs`: `hosts_are_the_patterns_for_one_name`. File: `a_broken_rule_is_named`. Pages: `a_name_is_used_once`. ssh: `a_name_never_reaches_ssh_as_an_option`. |
| A host that is a target listed twice | Pages: `targets_come_before_the_hosts_of_the_ssh_config`, `an_empty_list_of_hosts_is_named`. |
| No check before a save | ssh: `a_refusal_of_ssh_leads_to_its_row`, `a_check_of_many_targets_shares_the_work`, `an_ssh_that_does_not_answer_is_ended`, `settings_can_be_saved_without_an_ssh`. Pages: `a_refused_option_is_shown_under_its_row_and_not_saved`, `settings_are_saved_without_an_ssh_to_check_them`. `a_save_is_cancelled_while_ssh_is_asked` (`src/settings/service.rs`). |
| The ssh folder left when an Instance ends | `an_ssh_folder_goes_with_its_instance` (`src/recovery/catalog/tests.rs`). |
| A save that can not be cancelled while `ssh` is asked | `a_save_is_cancelled_while_ssh_is_asked` (`src/settings/service.rs`). |
| The targets lost by Restore Defaults | Pages: `restoring_the_defaults_keeps_the_targets`. |
| The refused row not shown | Pages: `a_refused_option_is_shown_under_its_row_and_not_saved`. |
| The "not checked" note not shown | Pages: `settings_are_saved_without_an_ssh_to_check_them`. |
| A question that goes on after its page is left | Not caught at first: there was no test. Added: `a_question_ends_with_its_page` (pages). |
| Old values shown again for a changed draft | Pages: `values_in_effect_include_what_is_not_saved_yet`. |
| A refusal kept after an edit | Pages: `a_refused_option_is_shown_under_its_row_and_not_saved`. |
| Changes allowed in a read-only Settings | Pages: `a_read_only_session_shows_the_pages`. |
| A call that can write in the code that reads the ssh config | ssh: `only_the_ssh_folder_is_written_to`. |

After the second review five more were planted, and all were caught:

| Fault | Tests that failed |
| --- | --- |
| The names of the hosts not compared when hosts arrive | Pages: `hosts_that_come_in_do_not_take_a_click`. |
| The cursor kept by its place after a reload | Pages: `a_page_stays_open_while_its_target_exists`. |
| The reason under an open field not in the layout's signature | Pages: `a_field_without_room_for_its_buttons_has_them_below`, `a_name_is_used_once`, `a_target_is_added_and_edited_in_place`, `options_are_added_edited_and_deleted`, `the_number_of_targets_has_a_limit`. |
| The question left open after a click in the sidebar | Pages: `a_target_is_deleted_after_a_question`. |
| The ssh folder not closed at quit | ssh: `quitting_ends_what_runs`. |

### Regression

On Linux, with `ulimit -Sn 256`, at `245fc3d`: 1,893 tests pass, of them
1,580 unit tests, 216 terminal tests and 97 others. At `552dc3d` there
were 1,887, of them 1,574 unit tests; the six new ones are named in the
table above. `cargo fmt --check` passes. Clippy passes with warnings
denied, also for `aarch64-apple-darwin`, where it only checks types. The
7 tmux tests and the 6 X11 clipboard tests, which are ignored in
ordinary runs, pass too.

GitHub: all jobs passed at `1a1edb3`, on Linux and on macOS, the tmux
tests on macOS among them. Pull request 77 shows the jobs of the later
commits.

### Other checks

- ede `0.4.0`, the real program, with a settings file that has `[ssh]`:
  `Settings error`, every setting at its default, the file not touched.

### Not run

- macOS outside GitHub's jobs (Regression).
- A real OpenSSH older than 9.6. Versions 7.9, 8.4, 8.5 and 8.7 are
  stand-ins that print the version.
- The parts marked "Without a test" in the table above.
- The live check L7 of [stage 12](12_final_checks.md) in real terminals:
  the hosts of a real ssh config, a bad option with `ssh`'s words, Values
  in effect against `ssh -G` typed in a terminal, and the ssh config's
  bytes and times afterwards. With it wait the other things that stage 12
  looks at for this stage: a user's ssh config with
  `CanonicalizeHostname` or a `Match final` block against real servers,
  and the ssh folder's path on macOS.
