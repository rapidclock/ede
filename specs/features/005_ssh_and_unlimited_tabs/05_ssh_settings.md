# 05 — SSH settings

Stage version `0.5.0-dev.5`. Base `feat/ssh-and-unlimited-tabs` with stage 04
merged. Implementation branch `stage/ssh_settings`. This stage touches no
code of stages 01 to 04 and may be built alongside them.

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
  then `/etc/ssh/ssh_config`. `~` is the home folder of the user's account
  record, which is what `ssh` uses; `HOME` is not consulted.
- **ede target.** A target stored in ede's `config.toml`.
- **Global options.** ssh options that ede adds to every connection it
  makes. They are the weakest: a target's own value and the ssh config both
  win over them.

## Order of options

For every parameter `ssh` uses the first value it obtains. ede therefore
gives `ssh` one generated configuration file per target, `-F FILE`, in this
order:

```text
Host NAME                       1. the ede target's own options, if there is one
    HostName …
    Port …
    User …
    ServerAliveInterval …           (only when the target has its own drop time)
    ServerAliveCountMax 3
    KEY VALUE …
Host *
Include /home/rt/.ssh/config    2. the user's ssh config, if the file exists
Host *
Include /etc/ssh/ssh_config     3. the system's ssh config, if the file exists
Host *                          4. Global options, then ede's defaults
    KEY VALUE …
    ServerAliveInterval 15          (from the general drop time)
    ServerAliveCountMax 3
    ConnectTimeout 15
```

- `ssh`'s built-in defaults come last, as always.
- A parameter that may be given several times adds up across the four
  places, as in any ssh config; `IdentityFile` is the common case.
- Options that ede needs to control are given on the command line with
  `-o`, where nothing can override them ([below](#options-ede-sets-itself)).
- The user and the port of a typed address (`ssh://user@server:port/…`,
  stage 07) are given with `-l` and `-p` and so win over every file.
- The file is written to the Instance's `work` folder with mode 0600 just
  before `ssh` is started and removed afterwards. Verified with OpenSSH 9.6:
  a target's `Port` wins over the ssh config's; the ssh config's
  `ServerAliveInterval` wins over the general one; `IdentityFile` lists both.

## The Settings section

The sidebar gains **SSH** between Remote and Keyboard Shortcuts (compact
label `SSH`). While it is selected its pages are listed under it, as
Remote's are: **Targets**, **Global Options**, **Connection**. The section
shares the draft, **Save**, **Discard**, **Reload** and **Restore Defaults**
with the other sections.

### Targets

```text
┌ Settings · SSH › Targets · ~/.config/ede/config.toml ────────────────────────────────────────────┐
│[Editor]             │Targets stored by ede                                                       │
│[Highlighting]       │[ + ]                                                                       │
│[Clipboard]          │[ - ] buildbox      rt@buildbox.lan                                        ›│
│[Recovery]           │[ - ] nas           admin@192.168.1.20:2222                                ›│
│[Remote]             │Hosts from your ssh config                                                  │
│>SSH<                │      web1          rt@web1.example.com                                    ›│
│ >Targets<           │      db-staging    deploy@10.0.4.17:2222                                  ›│
│  Global Options     │      backup        backup.example.net                                     ›│
│  Connection         │                                                                            │
│[Keyboard Shortcuts] │                                                                            │
│                     │                                                                            │
│[Reload] [Restore Defaults]                                                [Save] [Discard] [Exit]│
└──────────────────────────────────────────────────────────────────────────────────────────────────┘
```

- **ede targets** come first, in the order of the file, under the green
  `[ + ]`. `[ + ]` asks for a name on its row (`[Add] [Cancel]`, as the
  domain lists do) and opens the new target's page. A target's red `[ - ]`,
  or Delete, asks `[Delete] [Cancel]` on the same row.
- **Hosts from your ssh config** are listed below, in the order `ssh` reads
  them. They have no `[ - ]`. When there are none the heading is followed by
  the dim line `No hosts found in ~/.ssh/config`.
- The text after a name is `[user@]host[:port]` as the entry itself gives
  them: an ede target's fields, or the `User`, `HostName` and `Port` written
  in that host's own `Host` block. Parts that are not written are left out.
  It is a reminder, not the values in effect.
- An ede target with the name of an ssh config host is listed once, among
  the ede targets, with `· also in ssh config` after its text. Its options
  come first and the ssh config's follow, by the order above.
- Enter or a click on a row opens that target's page.

**Reading host names from the ssh config.** ede lists a host for every
pattern on a `Host` line that has no `*`, `?` or leading `!`, in
`~/.ssh/config` and the files it pulls in with `Include` (relative paths
are under `~/.ssh`, `~` and wildcards work, at most 16 levels deep, as
`ssh` does). `Match` blocks give no names. Keywords are matched without
regard to case, and `Host=name` and double quotes are understood. A file
that is missing or unreadable gives no names and no error. At most 1,000
hosts and 1 MiB per file are read. Nothing else in the file is interpreted
by ede; every question about values goes to `ssh -G`.

### A target's page

```text
┌ Settings · SSH › Targets › buildbox · ~/.config/ede/config.toml * ───────────────────────────────┐
│[Editor]             │Server                                                                      │
│[Highlighting]       │ Name                      buildbox                                         │
│[Clipboard]          │ Host                      buildbox.lan                                     │
│[Recovery]           │ Port                      22 (default)                                     │
│[Remote]             │ User                      rt                                               │
│>SSH<                │Keys and identity                                                           │
│ >Targets<           │ Key file                  ~/.ssh/id_ed25519                                │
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
| Name | `name` | Required. 1 to 64 characters from letters, digits, `.`, `_` and `-`; does not start with `-` or `.`. Unique among ede targets, ignoring case. It is what the user picks in Open Remote and what `ssh` is given as the host. |
| Host | `host` → `HostName` | Optional. A host name or address. Without it the name is the host, or the ssh config's `HostName` for that name applies. Same characters as Name plus `:` for IPv6; does not start with `-`. |
| Port | `port` → `Port` | Optional, 1 to 65,535. Shown as `22 (default)` when not set. |
| User | `user` → `User` | Optional. Up to 64 characters, none of them a blank, a control character or a leading `-`. |
| Key file | `IdentityFile` | A path; `~` is allowed. One value here; more can be added under More options. |
| Jump host | `ProxyJump` | As `ssh` takes it. |
| UserKnownHostsFile, StrictHostKeyChecking, Ciphers, KexAlgorithms, HostKeyAlgorithms, MACs, PubkeyAcceptedAlgorithms | The option of that name | As `ssh` takes them. |
| Drop a silent connection after (s) | `drop_silent_after_seconds` | Optional, 5 to 3,600 ([Connection](#connection)). |
| More options (N) › | `options` | A list page of key and value rows ([below](#option-rows)). |
| Values in effect › | not stored | [Below](#values-in-effect). |

- Enter on a row edits it in place with `[Save] [Cancel]`, as the domain
  lists do. An empty value means "not set" and removes the key.
- A value is at most 1,024 bytes and has no line break or NUL.
- The page of an ssh config host that has no ede target shows the dim line
  `From your ssh config. ede does not change that file.`, then only
  **Values in effect ›** and the button `[Add ede options for this host]`,
  which creates an ede target of that name with nothing else set and opens
  its page.
- `[Back]`, or Escape, returns to Targets.

### Option rows

**More options** of a target and the **Global Options** page are lists of
ssh options. Global Options starts with the line `Used for every SSH
connection unless the target or your ssh config sets the option`.

```text
│Used for every SSH connection unless the target or your ssh config sets the option               │
│[ + ]                                                                                             │
│[ - ] AddKeysToAgent            yes                                                               │
│[ - ] IdentityFile              ~/.ssh/id_work                                                    │
│[ - ] IdentityFile              ~/.ssh/id_ed25519                                                 │
```

- `[ + ]` opens a row with two fields, `Key` and `Value`, and
  `[Add] [Cancel]`. Tab moves between the fields. Enter on a row edits it
  with `[Save] [Cancel]`; `[ - ]` or Delete asks `[Delete] [Cancel]`.
- A key is an ssh option name: a letter followed by letters and digits, at
  most 64. It is stored as typed and compared without regard to case.
- The same key may appear more than once only for the options that `ssh`
  adds up: `IdentityFile`, `CertificateFile`, `SendEnv`, `SetEnv`. Another
  repeated key is refused with `KEY is already set`.
- A key that has its own row on the target's page is shown there, not under
  More options, whichever way it was entered.
- Refused keys, with the text shown under the row:

  | Key | Text |
  | --- | --- |
  | `Host`, `Match`, `Include` | `KEY is not an option. Add a target instead.` |
  | `HostName`, `Port`, `User` in a target | `Use the KEY row of the target.` |
  | `ServerAliveInterval`, `ServerAliveCountMax` | `Use "Drop a silent connection after" instead.` |
  | Any option of [the next section](#options-ede-sets-itself) | `ede sets KEY itself for its connections.` |

- At most 64 options per list and 256 ede targets.

### Connection

```text
│Dropped connections                                                         │
│ Drop a silent connection after (s) 45 (default)   5–3,600                  │
│ ede asks the server for a sign of life and drops the connection when none  │
│ arrives in this time. Your ssh config and a target's own value come first. │
```

- **Drop a silent connection after (s)**: 5 to 3,600, default 45. Stored as
  `drop_silent_after_seconds`.
- ede gives `ssh` the time as `ServerAliveInterval` = the seconds divided
  by 3, rounded up, and `ServerAliveCountMax` = 3. 45 s is 15 and 3.
- The general value goes last in the generated file, so an ssh config that
  sets either option wins for the hosts it applies to. A target's own value
  goes first and wins over everything.
- The two dim lines are part of the page.

### Values in effect

Opened from a target's page. ede writes the generated file for the draft as
it stands and runs `ssh -G -F FILE NAME` with the `-o` options of the next
section.

```text
┌ Settings · SSH › Targets › web1 › Values in effect · ~/.config/ede/config.toml ──────────────────┐
│ …                   │What ssh will use for web1                                                  │
│                     │ Host                      web1.example.com                                 │
│                     │ Port                      22                                               │
│                     │ User                      rt                                               │
│                     │ Key files                 ~/.ssh/id_ed25519, ~/.ssh/id_work                │
│                     │ Jump host                 none                                             │
│                     │ UserKnownHostsFile        ~/.ssh/known_hosts ~/.ssh/known_hosts2           │
│                     │ StrictHostKeyChecking     ask                                              │
│                     │ Ciphers                   chacha20-poly1305@openssh.com,aes128-ctr,…       │
│                     │ KexAlgorithms             sntrup761x25519-sha512@openssh.com,…             │
│                     │ HostKeyAlgorithms         ssh-ed25519-cert-v01@openssh.com,…               │
│                     │ MACs                      umac-64-etm@openssh.com,…                        │
│                     │ PubkeyAcceptedAlgorithms  ssh-ed25519-cert-v01@openssh.com,…               │
│                     │ Drop a silent connection after   100 s (ServerAliveInterval 20 × 5)        │
│                     │ All values (87) ›                                                          │
│[Back]                                                                     [Save] [Discard] [Exit]│
```

- The rows are read from `ssh -G`'s output (`hostname`, `port`, `user`,
  `identityfile`, `proxyjump`, and so on). The drop time is
  `serveraliveinterval` times `serveralivecountmax`; when the interval is 0
  it reads `never (ServerAliveInterval 0)`.
- A value too long for the row ends with `…`. **All values (N) ›** lists
  every line `ssh -G` printed, sorted by key, read-only, scrolling.
- The page is read-only. While `ssh` runs it shows `Asking ssh…`. `ssh -G`
  is given 5 seconds and runs off the interface thread; past that the page
  shows `ssh did not answer in 5 seconds`.
- When `ssh` refuses the configuration the page shows its message
  ([Checking](#checking-with-ssh)) in place of the rows.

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
| `PermitLocalCommand` | `no` | Nothing should run on this computer as a side effect. |
| `EscapeChar` | `none` | The data must pass unchanged. |
| `LogLevel` | `INFO` | ede shows and recognizes `ssh`'s messages. |
| `ControlMaster`, `ControlPath`, `ControlPersist` | Stage 06 | ede uses a private shared connection of its own. |

They are also the keys the option rows refuse, together with
`LocalForward`, `RemoteForward`, `DynamicForward`, `Tunnel`, `TunnelDevice`,
`LocalCommand`, `SessionType`, `StdinNull` and `ForkAfterAuthentication`.

`BatchMode`, `PreferredAuthentications`, `NumberOfPasswordPrompts`,
`ForwardAgent` and every other option are the user's to set.

## Checking with ssh

- **Finding ssh.** ede runs the `ssh` found on `PATH`. `ssh -V` is run once
  when the SSH section, Open Remote or a connection first needs it; the
  answer is kept for the Instance. OpenSSH 8.4 or newer is required
  (stage 06 needs `SSH_ASKPASS_REQUIRE`).
  - No `ssh`: the SSH pages show `ssh was not found on this computer.
    Install OpenSSH to connect to servers.` above their rows. Settings can
    still be edited and saved; options are not checked, and the diagnostic
    `SSH options were not checked: ssh was not found` is added.
  - Older than 8.4, or not OpenSSH: `OpenSSH 8.4 or newer is needed. Found:
    VERSION LINE`. Same handling.
- **On Save.** Before the draft is written, ede writes the generated file
  for each ede target that the draft changed, and one for a host name that
  matches no target when Global options or the general drop time changed,
  and runs `ssh -G` on each (at most 4 at a time, 5 seconds each).
  - Exit status 0: accepted.
  - Otherwise `ssh`'s first message is shown under the row it concerns and
    in the diagnostics, and nothing is saved. `ssh` names the line of the
    generated file (`FILE: line 7: Bad configuration option: foo`, `FILE
    line 7: Bad SSH2 cipher spec 'x'.`, `FILE line 7: unsupported option
    "maybe".`). ede maps the line to the row and shows the text after the
    line number, as in `ssh: Bad configuration option: foo`. A message
    without a line of the target's own part or the Global part (for example
    one about the user's ssh config) is shown under the target's name with
    the file and line `ssh` gave.
  - No answer in 5 seconds: `ssh did not answer in 5 seconds; options were
    not checked` under the target, and the save is refused. **Save** can be
    pressed again.
- A settings file that is loaded (at start or on Reload) is not run through
  `ssh`. Its SSH part is checked only for the rules of this document
  (names, lengths, refused keys, ranges). A file that breaks them is
  rejected as any invalid settings file is today, with a diagnostic that
  names the key.
- `ssh -G` evaluates the user's ssh config, including any `Match exec` in
  it, as every `ssh` command does. ede adds nothing that runs a program.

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
- **Restore Defaults** removes Global options and the general drop time
  from the draft. It keeps the ede targets, and says so in the confirmation
  it already shows: `Targets stored by ede are kept.`
- ede 0.4.x rejects a `config.toml` with an `[ssh]` table as it rejects any
  unknown key, and runs on its defaults with a warning. The README says so.

## Code

- A new module `src/ssh/`: `hosts.rs` (host names from the ssh config),
  `options.rs` (targets, option rules, the generated file), `probe.rs`
  (`ssh -V`, `ssh -G`, mapping of messages). No type of the module depends
  on the interface.
- Settings values in a new `src/settings/ssh.rs`, read and written through
  `file.rs`; pages in a new `src/app/settings_ui/ssh.rs` beside
  `shortcuts.rs`. `Section` in
  [`src/app/settings_ui.rs`](../../../src/app/settings_ui.rs) gains `Ssh`.
- `ssh` is run with `std::process::Command`: arguments as a list, never
  through a shell; stdin from `/dev/null`; the environment as ede's own.
  The host name is the last argument and is never allowed to start with
  `-`; `--` is not relied on.

## README

A section "SSH" under configuration: the three pages, the order of options
with the four places, the drop time, the options ede sets itself, that ede
reads `~/.ssh/config` and never writes it, the TOML keys with ranges, and
the note about 0.4.x.

## Acceptance and checks

Tests that run `ssh` use the system's OpenSSH and are skipped with a
printed reason where none is installed; CI installs it. Tests point ede at
a test ssh config through a parameter of `src/ssh/`, not through `HOME`.

| Check | Criterion |
| --- | --- |
| C1 | **Host names.** A table of ssh config texts gives the expected names: several patterns on one line, wildcards and negations left out, `Host=a`, quoted names, keyword case, comments, `Match` blocks skipped, `Include` with a relative path, a wildcard, `~`, a missing file, a loop and 17 levels; the 1,000 host and 1 MiB caps. |
| C2 | **Order.** For a matrix of one parameter set in each subset of the four places (target, user's ssh config, system config, Global), `ssh -G` on the generated file reports the value of the first place in order. Run for `Port`, `Ciphers`, `StrictHostKeyChecking` and `ServerAliveInterval`. For `IdentityFile` it reports every value, in order. |
| C3 | **Drop time.** General 45 s gives interval 15 and count 3; 5 s gives 2 and 3; a target's 20 s gives 7 and 3 in the target's block and wins over an ssh config that sets 60 and 5; with the ssh config setting only the interval to 20, Values in effect shows `60 s (ServerAliveInterval 20 × 3)`. |
| C4 | **Options ede sets itself.** With `RemoteCommand`, `RequestTTY force`, `LocalForward`, `ControlMaster auto` and `LogLevel QUIET` in the ssh config, `ssh -G` with ede's arguments reports ede's values. |
| C5 | **Rules of rows.** Each rule of the target page and of option rows is a unit test: name characters and uniqueness, leading `-`, port range, value length and line breaks, repeated keys, each refused key with its text, the caps. |
| C6 | **ssh's refusals.** A bad key, a bad cipher list and a bad `StrictHostKeyChecking` value in a target, and a bad key in Global options, each refuse Save, show `ssh`'s words under the right row, and leave `config.toml` untouched. Fixing the row saves. |
| C7 | **No ssh, old ssh.** With `PATH` holding no `ssh`, and with a stand-in that reports `OpenSSH_7.9`, the pages show the two messages, Save works and adds the diagnostic. |
| C8 | **The ssh config is never written.** With the test ssh config and its included file read-only and their bytes, sizes and modification times recorded: after adding, editing and deleting targets, saving, opening Values in effect for an ede target and an ssh config host, and `[Add ede options for this host]`, all are unchanged. A unit test over `src/ssh/` finds no call that opens a path for writing except in the Instance's `work` folder. |
| C9 | **Generated files** are in `work`, mode 0600, and gone after each `ssh -G`. A value with a line break can not reach one (refused before); a value with `#`, quotes and blanks arrives at `ssh -G` as typed. |
| C10 | **Settings file.** Round trip of every field; comments and unrelated tables kept; a file with a refused key, a duplicate target name or a port of 0 is rejected with a diagnostic naming the key; Restore Defaults keeps targets; the 0.4.0 settings reader (existing test fixtures) rejects a file with `[ssh]`. |
| C11 | **Pages.** Interface tests on the Settings state and drawn rows: sidebar with SSH and its three pages, compact layout, Targets with both lists and the empty case, the target page's rows and in-place edit, More options, Global Options, Connection with its two lines, Values in effect with `Asking ssh…`, a refusal and a timeout (a stand-in `ssh` that sleeps), All values, focus order and Back. |
| C12 | A terminal test: open Settings, add a target, set Host, Port and Key file, Save, quit, relaunch: the target is listed and `config.toml` holds it. |
| Regression | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`, the ignored tmux tests as CI runs them. |

Mutation checks:

- With the target's block moved after the `Include` lines, C2 fails.
- With the `-o RemoteCommand=none` argument removed, C4 fails.
- With the check for a line break in a value removed, C9 fails.
- With the leading `-` rule for names removed, C5 fails, and a test shows
  that `-oProxyCommand=…` as a name never reaches `ssh` as an option.

## Validation record

Status: pending. Design draft; no check has been run.
