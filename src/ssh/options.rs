//! Targets and ssh options as ede stores them, the rules for them, and the
//! configuration file that ede generates from them.
//!
//! Nothing here reads or writes a file. The rules keep a value from becoming
//! more than one line of the generated file, and a name from becoming an
//! option of `ssh`. Everything else is for `ssh` itself to judge.

use super::probe::Version;
use std::{os::unix::ffi::OsStrExt, path::Path};

/// The most targets that ede stores.
pub(crate) const TARGETS: usize = 256;
/// The most values in one list of options.
pub(crate) const VALUES: usize = 64;
/// The longest value, in bytes.
const VALUE_BYTES: usize = 1024;
/// The longest host name or address, in characters.
const HOST_CHARS: usize = 255;
/// The longest name of a target, and the longest user name, in characters.
const NAME_CHARS: usize = 64;

/// The key with a row of its own that may hold several values. The first is in
/// that row; the others are among the further options.
pub(crate) const KEY_FILE: &str = "IdentityFile";
/// The jump hosts of a target.
pub(crate) const JUMP_HOST: &str = "ProxyJump";

/// The options that `ssh` adds up when they are given several times. Of every
/// other option it takes the first value only.
const ADDING: [&str; 3] = [KEY_FILE, "CertificateFile", "SendEnv"];

/// Options that ede gives `ssh` itself with every connection, on the command
/// line, where neither a target nor an ssh config can change them.
const FIXED: [(&str, &str); 9] = [
    // A command of the user's would replace the file transfer.
    ("RemoteCommand", "none"),
    // The connections carry data, not a terminal, and must not change it.
    ("RequestTTY", "no"),
    ("EscapeChar", "none"),
    // Nothing is forwarded, and nothing runs here as a side effect.
    ("ClearAllForwardings", "yes"),
    ("ForwardX11", "no"),
    // Nothing that ede runs on a server logs in from there. As long as the user's agent
    // is forwarded, whoever controls the server can use its keys.
    ("ForwardAgent", "no"),
    ("PermitLocalCommand", "no"),
    // ede reads the messages, and one line of this level tells it that the
    // server answered. With a pattern in the second one, `ssh` would write in front
    // of each message where in its source it comes from.
    ("LogLevel", "DEBUG1"),
    ("LogVerbose", "none"),
];

/// Like [`FIXED`], for OpenSSH 8.7 and newer, where these options exist. With
/// `yes`, `ssh` would not read what ede sends, or leave ede after the login.
const FIXED_SINCE_8_7: [(&str, &str); 2] = [("StdinNull", "no"), ("ForkAfterAuthentication", "no")];

/// Options that ede sets or rules out beside [`FIXED`] and
/// [`FIXED_SINCE_8_7`]: the shared connection is ede's own, and there are no
/// forwardings, tunnels, local commands or other kinds of session.
const KEPT_BY_EDE: [&str; 10] = [
    "ControlMaster",
    "ControlPath",
    "ControlPersist",
    "LocalForward",
    "RemoteForward",
    "DynamicForward",
    "Tunnel",
    "TunnelDevice",
    "LocalCommand",
    "SessionType",
];

/// Global options that `ssh` uses between its two readings of the
/// configuration. In a block for the second reading they would do nothing.
const BETWEEN_READINGS: [&str; 5] = [
    "CanonicalizeHostname",
    "CanonicalDomains",
    "CanonicalizeFallbackLocal",
    "CanonicalizeMaxDots",
    "CanonicalizePermittedCNAMEs",
];

/// The arguments that set [`FIXED`] for this version of `ssh`.
pub(crate) fn fixed(version: Version) -> impl Iterator<Item = String> {
    let newer = FIXED_SINCE_8_7
        .into_iter()
        .filter(move |_| version >= Version::new(8, 7));
    FIXED
        .into_iter()
        .chain(newer)
        .flat_map(|(key, value)| ["-o".to_owned(), format!("{key}={value}")])
}

/// Which list an option is in. The rules differ a little.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Scope {
    /// Used for every connection.
    Global,
    /// Used for one target.
    Target,
}

/// Whether both are the same option for `ssh`.
pub(crate) fn same_key(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

fn is_one_of<'a>(key: &str, keys: impl IntoIterator<Item = &'a str>) -> bool {
    keys.into_iter().any(|other| same_key(key, other))
}

/// Whether `ssh` adds up the values of this option.
pub(crate) fn adds_up(key: &str) -> bool {
    is_one_of(key, ADDING)
}

/// Check that `key` can be an option of this list. The error is for the user.
pub(crate) fn check_key(key: &str, scope: Scope) -> Result<(), String> {
    let mut letters = key.bytes();
    if key.len() > NAME_CHARS
        || !letters
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic())
        || !letters.all(|byte| byte.is_ascii_alphanumeric())
    {
        return Err("The key is an ssh option: a letter, then letters and digits".into());
    }
    if is_one_of(key, ["Host", "Match", "Include"]) {
        return Err(format!("{key} is not an option. Add a target instead."));
    }
    if scope == Scope::Target {
        for (option, row) in [("HostName", "Host"), ("Port", "Port"), ("User", "User")] {
            if same_key(key, option) {
                return Err(format!("Use the {row} row of the target."));
            }
        }
    }
    if is_one_of(key, ["ServerAliveInterval", "ServerAliveCountMax"]) {
        return Err("Use \"Drop a silent connection after\" instead.".into());
    }
    let fixed = FIXED.iter().chain(&FIXED_SINCE_8_7).map(|(key, _)| *key);
    if is_one_of(key, fixed.chain(KEPT_BY_EDE)) {
        return Err(format!("ede sets {key} itself for its connections."));
    }
    Ok(())
}

/// Check that `value` is one line of a file that `ssh` can read. What is in
/// it is for `ssh` to judge.
pub(crate) fn check_value(value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err("Enter a value".into());
    }
    if value.len() > VALUE_BYTES {
        return Err("A value has at most 1,024 bytes".into());
    }
    if value.contains(['\n', '\r', '\0']) {
        return Err("A value is one line of text".into());
    }
    Ok(())
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
}

/// Check the name of a target. `ssh` gets it as the host, the last of its
/// arguments, so it must never look like an option.
pub(crate) fn check_name(name: &str) -> Result<(), String> {
    if (1..=NAME_CHARS).contains(&name.len())
        && name.bytes().all(is_name_byte)
        && !name.starts_with(['-', '.'])
    {
        Ok(())
    } else {
        Err(
            "A name has 1 to 64 letters, digits, dots, _ and -, and does not start with - or a dot"
                .into(),
        )
    }
}

/// Check a host name or address.
pub(crate) fn check_host(host: &str) -> Result<(), String> {
    if (1..=HOST_CHARS).contains(&host.len())
        && host.bytes().all(|byte| is_name_byte(byte) || byte == b':')
        && !host.starts_with('-')
    {
        Ok(())
    } else {
        Err(
            "A host is a name or an address: letters, digits, dots, _, - and :, without brackets"
                .into(),
        )
    }
}

/// Check a user name.
pub(crate) fn check_user(user: &str) -> Result<(), String> {
    if (1..=NAME_CHARS).contains(&user.len())
        && user
            .bytes()
            .all(|byte| is_name_byte(byte) || matches!(byte, b'@' | b'+'))
        && !user.starts_with('-')
    {
        Ok(())
    } else {
        Err(
            "A user has 1 to 64 letters, digits, dots, _, -, @ and +, and does not start with -"
                .into(),
        )
    }
}

/// Read a port number.
pub(crate) fn parse_port(text: &str) -> Result<u16, String> {
    text.parse()
        .ok()
        .filter(|port| *port != 0 && text.bytes().all(|byte| byte.is_ascii_digit()))
        .ok_or_else(|| "Enter a whole number from 1 to 65,535".into())
}

/// One option and its values. Only an option that adds up has several.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Setting {
    /// The name as the user typed it.
    pub key: String,
    /// The values as typed, at least one.
    pub values: Vec<String>,
}

/// The place of one value in [`Options`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Slot {
    /// The option, counted in the order of the list.
    pub setting: usize,
    /// The value of this option.
    pub value: usize,
}

/// A list of ssh options, in the alphabetical order of their names. Names are
/// kept as typed, and compared without regard to case, as `ssh` does.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Options(Vec<Setting>);

impl Options {
    /// Every option, in order.
    pub(crate) fn settings(&self) -> &[Setting] {
        &self.0
    }

    /// Every value with its place, in order.
    pub(crate) fn values(&self) -> impl Iterator<Item = (Slot, &str, &str)> {
        self.0.iter().enumerate().flat_map(|(setting, entry)| {
            let slot = move |value| Slot { setting, value };
            entry
                .values
                .iter()
                .enumerate()
                .map(move |(index, value)| (slot(index), entry.key.as_str(), value.as_str()))
        })
    }

    /// The value at `slot`, with its key.
    pub(crate) fn at(&self, slot: Slot) -> Option<(&str, &str)> {
        let entry = self.0.get(slot.setting)?;
        Some((&entry.key, entry.values.get(slot.value)?))
    }

    /// The first value of `key`.
    pub(crate) fn first(&self, key: &str) -> Option<&str> {
        let entry = self.0.iter().find(|entry| same_key(&entry.key, key))?;
        entry.values.first().map(String::as_str)
    }

    fn place(&self, key: &str) -> Result<usize, usize> {
        let key = key.to_ascii_lowercase();
        self.0
            .binary_search_by_key(&key, |entry| entry.key.to_ascii_lowercase())
    }

    /// Add a value. An option that adds up gets it after its other values.
    pub(crate) fn add(&mut self, key: &str, value: &str, scope: Scope) -> Result<Slot, String> {
        check_key(key, scope)?;
        check_value(value)?;
        if self.values().count() >= VALUES {
            return Err(format!("At most {VALUES} options"));
        }
        match self.place(key) {
            Ok(setting) if adds_up(key) => {
                let values = &mut self.0[setting].values;
                values.push(value.to_owned());
                Ok(Slot {
                    setting,
                    value: values.len() - 1,
                })
            }
            Ok(_) => Err(format!("{key} is already set")),
            Err(setting) => {
                self.0.insert(
                    setting,
                    Setting {
                        key: key.to_owned(),
                        values: vec![value.to_owned()],
                    },
                );
                Ok(Slot { setting, value: 0 })
            }
        }
    }

    /// Put another key or value at `slot`. Nothing changes on an error.
    pub(crate) fn replace(
        &mut self,
        slot: Slot,
        key: &str,
        value: &str,
        scope: Scope,
    ) -> Result<Slot, String> {
        check_key(key, scope)?;
        check_value(value)?;
        let old = self.at(slot).ok_or("That option was removed")?.0;
        if same_key(old, key) {
            // The same option, perhaps in other letters: it keeps its place.
            let entry = &mut self.0[slot.setting];
            entry.key = key.to_owned();
            entry.values[slot.value] = value.to_owned();
            return Ok(slot);
        }
        let mut changed = self.clone();
        changed.remove(slot);
        let slot = changed.add(key, value, scope)?;
        *self = changed;
        Ok(slot)
    }

    /// Remove the value at `slot`, and the option with its last value.
    pub(crate) fn remove(&mut self, slot: Slot) {
        let Some(entry) = self.0.get_mut(slot.setting) else {
            return;
        };
        if slot.value < entry.values.len() {
            entry.values.remove(slot.value);
        }
        if entry.values.is_empty() {
            self.0.remove(slot.setting);
        }
    }

    /// Set the first value of `key`, or remove it without a `value`. This is
    /// what a row for one option does.
    pub(crate) fn set_first(&mut self, key: &str, value: Option<&str>) -> Result<(), String> {
        let first = self
            .place(key)
            .ok()
            .map(|setting| Slot { setting, value: 0 });
        match (first, value) {
            (Some(slot), Some(value)) => {
                let key = self.0[slot.setting].key.clone();
                self.replace(slot, &key, value, Scope::Target)?;
            }
            (Some(slot), None) => self.remove(slot),
            (None, Some(value)) => {
                self.add(key, value, Scope::Target)?;
            }
            (None, None) => {}
        }
        Ok(())
    }
}

/// A server that is stored by ede.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Target {
    /// What the user picks, and what `ssh` gets as the host.
    pub name: String,
    /// The host name or address, when it is not the name.
    pub host: Option<String>,
    /// The port, when it is not the default.
    pub port: Option<u16>,
    /// The user to log in as.
    pub user: Option<String>,
    /// Seconds of silence after which the connection is dropped.
    pub drop_after: Option<u64>,
    /// Further options, also those with a row of their own in Settings.
    pub options: Options,
}

impl Target {
    /// `[user@]host[:port]` as far as the target says it. An address with
    /// colons is in brackets when a port follows it.
    pub(crate) fn address(&self) -> String {
        address(self.user.as_deref(), self.host.as_deref(), self.port)
    }
}

/// `[user@]host[:port]`, without the parts that are not known.
pub(crate) fn address(user: Option<&str>, host: Option<&str>, port: Option<u16>) -> String {
    let mut text = String::new();
    if let Some(user) = user {
        text.push_str(user);
        text.push('@');
    }
    match (host, port) {
        (Some(host), Some(_)) if host.contains(':') => text.push_str(&format!("[{host}]")),
        (Some(host), _) => text.push_str(host),
        (None, _) => {}
    }
    if let Some(port) = port {
        text.push_str(&format!(":{port}"));
    }
    text
}

/// Everything about ssh in ede's settings.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Config {
    /// Every target, in the order of the file.
    pub targets: Vec<Target>,
    /// Options for every connection, weaker than any other place.
    pub options: Options,
    /// Seconds of silence after which a connection is dropped, unless the
    /// target or an ssh config says otherwise.
    pub drop_after: u64,
}

/// `ServerAliveInterval` for a drop after `seconds`. With
/// `ServerAliveCountMax 3`, `ssh` gives up after three such times.
pub(crate) fn interval(seconds: u64) -> u64 {
    seconds.div_ceil(3)
}

/// Where the fourth part of the generated file applies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Place {
    /// `Host *`: in the first reading. Right when `ssh` reads its
    /// configuration once.
    First,
    /// `Match final all`: in the second reading, so that values that the
    /// user's ssh config gives only there still win.
    Final,
}

/// A part of ede's settings that a line of the generated file came from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Origin {
    /// The target, or `None` for the Global options.
    pub target: Option<String>,
    /// What of it.
    pub part: Part,
}

/// See [`Origin`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Part {
    /// No single row.
    Whole,
    /// The Host row.
    Host,
    /// The Port row.
    Port,
    /// The User row.
    User,
    /// The drop time.
    DropAfter,
    /// A value of an option.
    Option(Slot),
}

/// The text of a generated file, with the origin of each line.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Text {
    /// What is in the file. The paths in it can hold any bytes.
    pub bytes: Vec<u8>,
    /// The origin of line `i + 1`, or `None` for a line of ede's own.
    pub origins: Vec<Option<Origin>>,
}

impl Text {
    fn line(&mut self, line: impl AsRef<[u8]>, origin: Option<Origin>) {
        self.bytes.extend_from_slice(line.as_ref());
        self.bytes.push(b'\n');
        self.origins.push(origin);
    }

    /// `KEY VALUE`, as typed. Quotes, `#` and blanks mean what they mean in
    /// an ssh config.
    fn option(&mut self, key: &str, value: &str, origin: Option<Origin>) {
        self.line(format!("    {key} {value}"), origin);
    }

    fn include(&mut self, path: &Path) -> Result<(), String> {
        let bytes = path.as_os_str().as_bytes();
        // A backslash is taken twice, by the quotes and as a pattern; `\"` is
        // not known to the oldest supported versions, which also differ in
        // what `%` and `$` mean here.
        if bytes.iter().any(|byte| b"*?[\"\\%$\n\r\0".contains(byte)) {
            return Err(format!(
                "ssh cannot include {}: its name holds a character with a special meaning. \
                 ede needs a plain path to your ssh config.",
                path.display()
            ));
        }
        self.line("Host *", None);
        self.line([b"Include \"", bytes, b"\""].concat(), None);
        Ok(())
    }
}

impl Config {
    /// The same without ede's limit for the first answer of a server, for a login
    /// through a jump host. The `ssh` of each jump host reads the same file, and would
    /// count the time that the user takes for a question of the jump host before it.
    /// A limit of the user's own holds as it does in a terminal.
    pub(crate) fn without_limit(mut self) -> Self {
        // Refused when the user has set it here.
        let _ = self.options.add("ConnectTimeout", "0", Scope::Global);
        self
    }

    /// The configuration file for `ssh -F`.
    ///
    /// Every target is in it, not only the one to connect to: for a jump host
    /// `ssh` starts another `ssh` with the same file, and a jump host can be a
    /// target of ede's.
    ///
    /// `user` and `system` are the ssh configs, when they exist. Fails when
    /// one of the paths can not be written so that every supported `ssh`
    /// reads it as that one file.
    pub(crate) fn generate(
        &self,
        user: Option<&Path>,
        system: Option<&Path>,
        place: Place,
    ) -> Result<Text, String> {
        let mut text = Text::default();
        for target in &self.targets {
            let origin = |part| {
                Some(Origin {
                    target: Some(target.name.clone()),
                    part,
                })
            };
            text.line(format!("Host {}", target.name), origin(Part::Whole));
            if let Some(host) = &target.host {
                text.option("HostName", host, origin(Part::Host));
            }
            if let Some(port) = target.port {
                text.option("Port", &port.to_string(), origin(Part::Port));
            }
            if let Some(user) = &target.user {
                text.option("User", user, origin(Part::User));
            }
            if let Some(seconds) = target.drop_after {
                text.drop_after(seconds, origin(Part::DropAfter));
            }
            for (slot, key, value) in target.options.values() {
                text.option(key, value, origin(Part::Option(slot)));
            }
        }
        for path in [user, system].into_iter().flatten() {
            text.include(path)?;
        }
        let global = |part| Some(Origin { target: None, part });
        let mut options: Vec<_> = self.options.values().collect();
        text.line("Host *", None);
        if place == Place::Final {
            for (slot, key, value) in
                options.extract_if(.., |(_, key, _)| is_one_of(key, BETWEEN_READINGS))
            {
                text.option(key, value, global(Part::Option(slot)));
            }
            text.line("Match final all", None);
        }
        for (slot, key, value) in options {
            text.option(key, value, global(Part::Option(slot)));
        }
        text.drop_after(self.drop_after, global(Part::DropAfter));
        text.option("ConnectTimeout", "15", None);
        Ok(text)
    }
}

impl Text {
    fn drop_after(&mut self, seconds: u64, origin: Option<Origin>) {
        let interval = interval(seconds).to_string();
        self.option("ServerAliveInterval", &interval, origin.clone());
        self.option("ServerAliveCountMax", "3", origin);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(entries: &[(&str, &str)]) -> Options {
        let mut options = Options::default();
        for (key, value) in entries {
            options.add(key, value, Scope::Target).unwrap();
        }
        options
    }

    fn listed(options: &Options) -> Vec<(&str, &str)> {
        options
            .values()
            .map(|(_, key, value)| (key, value))
            .collect()
    }

    /// The names of targets: what `ssh` can take as a host and never as an
    /// option.
    #[test]
    fn names_hosts_and_users_have_a_plain_form() {
        for name in ["a", "web1", "db-staging.example_x", "0", &"n".repeat(64)] {
            check_name(name).unwrap_or_else(|error| panic!("{name}: {error}"));
        }
        for name in [
            "",
            "-web1",
            "-oProxyCommand=touch",
            ".web1",
            "web 1",
            "web*",
            "web?",
            "!web",
            "web1\n",
            "wéb",
            "a:b",
            "a@b",
            "a/b",
            &"n".repeat(65),
        ] {
            assert!(check_name(name).is_err(), "{name:?}");
        }
        for host in ["web1.example.com", "10.0.0.1", "fe80::1", &"h".repeat(255)] {
            check_host(host).unwrap_or_else(|error| panic!("{host}: {error}"));
        }
        for host in [
            "",
            "-h",
            "[::1]",
            "a b",
            "%h",
            "a\nPort 1",
            &"h".repeat(256),
        ] {
            assert!(check_host(host).is_err(), "{host:?}");
        }
        for user in ["rt", "r.t+x@example.org", "_www", "0", &"u".repeat(64)] {
            check_user(user).unwrap_or_else(|error| panic!("{user}: {error}"));
        }
        for user in ["", "-l", "a b", "a:b", "dömäne", &"u".repeat(65)] {
            assert!(check_user(user).is_err(), "{user:?}");
        }
    }

    #[test]
    fn a_port_is_a_number_from_1_to_65535() {
        assert_eq!(parse_port("1"), Ok(1));
        assert_eq!(parse_port("65535"), Ok(65535));
        for text in ["", "0", "65536", "-1", "+22", "22 ", "ssh"] {
            assert!(parse_port(text).is_err(), "{text:?}");
        }
    }

    /// Every key that ede refuses, in any letters, with its text.
    #[test]
    fn refused_keys_say_what_to_do_instead() {
        for key in ["Host", "MATCH", "include"] {
            for scope in [Scope::Global, Scope::Target] {
                assert_eq!(
                    check_key(key, scope),
                    Err(format!("{key} is not an option. Add a target instead."))
                );
            }
        }
        for (key, row) in [("hostname", "Host"), ("Port", "Port"), ("USER", "User")] {
            assert_eq!(
                check_key(key, Scope::Target),
                Err(format!("Use the {row} row of the target."))
            );
            assert_eq!(check_key(key, Scope::Global), Ok(()));
        }
        for key in ["ServerAliveInterval", "serveralivecountmax"] {
            assert_eq!(
                check_key(key, Scope::Global),
                Err("Use \"Drop a silent connection after\" instead.".into())
            );
        }
        for key in [
            "RemoteCommand",
            "RequestTTY",
            "ClearAllForwardings",
            "ForwardX11",
            "PermitLocalCommand",
            "EscapeChar",
            "LogLevel",
            "LogVerbose",
            "ForwardAgent",
            "StdinNull",
            "ForkAfterAuthentication",
            "ControlMaster",
            "ControlPath",
            "ControlPersist",
            "LocalForward",
            "RemoteForward",
            "DynamicForward",
            "Tunnel",
            "TunnelDevice",
            "LocalCommand",
            "SessionType",
            "remotecommand",
        ] {
            for scope in [Scope::Global, Scope::Target] {
                assert_eq!(
                    check_key(key, scope),
                    Err(format!("ede sets {key} itself for its connections."))
                );
            }
        }
        for key in [
            "BatchMode",
            "PreferredAuthentications",
            "NumberOfPasswordPrompts",
            "ProxyCommand",
            "NoSuchOption",
        ] {
            assert_eq!(check_key(key, Scope::Target), Ok(()));
        }
        for key in ["", "1st", "Ciphers ", "a-b", "a=b", "ä", &"k".repeat(65)] {
            assert!(check_key(key, Scope::Global).is_err(), "{key:?}");
        }
    }

    /// A value stays one line. What it says is for `ssh` to judge.
    #[test]
    fn a_value_is_one_line() {
        for value in ["yes", "a # b", "\"x y\"", "  x ", "é", &"v".repeat(1024)] {
            assert_eq!(check_value(value), Ok(()), "{value:?}");
        }
        for value in [
            "",
            "  \t",
            "yes\nHost *",
            "yes\r",
            "a\0b",
            &"v".repeat(1025),
        ] {
            assert!(check_value(value).is_err(), "{value:?}");
        }
    }

    /// Options are kept sorted, compared without regard to case, and only
    /// those that `ssh` adds up can have several values.
    #[test]
    fn only_options_that_add_up_have_several_values() {
        let mut list = options(&[
            ("SendEnv", "LANG"),
            ("Ciphers", "aes128-ctr"),
            ("IdentityFile", "~/a"),
            ("identityfile", "~/b"),
        ]);
        assert_eq!(
            listed(&list),
            [
                ("Ciphers", "aes128-ctr"),
                ("IdentityFile", "~/a"),
                ("IdentityFile", "~/b"),
                ("SendEnv", "LANG"),
            ]
        );
        assert_eq!(
            list.add("ciphers", "aes256-ctr", Scope::Target),
            Err("ciphers is already set".into())
        );
        assert_eq!(
            list.add("SetEnv", "A=1", Scope::Global),
            Ok(Slot {
                setting: 3,
                value: 0
            })
        );
        assert!(list.add("SetEnv", "B=1", Scope::Global).is_err());
        assert!(
            list.add("CertificateFile", "~/c", Scope::Global).is_ok()
                && list.add("CertificateFile", "~/d", Scope::Global).is_ok()
        );
        assert_eq!(list.first("CIPHERS"), Some("aes128-ctr"));
        assert_eq!(list.first("MACs"), None);
    }

    /// Replacing a value moves it when its key changes, and changes nothing
    /// when the new one is refused.
    #[test]
    fn a_value_is_replaced_whole_or_not_at_all() {
        let mut list = options(&[("Ciphers", "a"), ("IdentityFile", "~/a"), ("MACs", "m")]);
        let slot = |setting, value| Slot { setting, value };
        list.add("IdentityFile", "~/b", Scope::Target).unwrap();
        let before = list.clone();
        assert!(
            list.replace(slot(0, 0), "macs", "x", Scope::Target)
                .is_err()
        );
        assert!(
            list.replace(slot(0, 0), "Port", "1", Scope::Target)
                .is_err()
        );
        assert!(
            list.replace(slot(0, 0), "Ciphers", "\n", Scope::Target)
                .is_err()
        );
        assert!(
            list.replace(slot(9, 0), "Ciphers", "x", Scope::Target)
                .is_err()
        );
        assert_eq!(list, before);
        assert_eq!(
            list.replace(slot(1, 1), "Compression", "yes", Scope::Target),
            Ok(slot(1, 0))
        );
        assert_eq!(
            listed(&list),
            [
                ("Ciphers", "a"),
                ("Compression", "yes"),
                ("IdentityFile", "~/a"),
                ("MACs", "m"),
            ]
        );
        list.remove(slot(2, 0));
        list.remove(slot(7, 0));
        assert_eq!(list.first(KEY_FILE), None);
        assert_eq!(list.at(slot(2, 0)), Some(("MACs", "m")));
    }

    #[test]
    fn a_list_has_at_most_64_values() {
        let mut list = Options::default();
        for index in 0..VALUES {
            list.add("IdentityFile", &format!("~/{index}"), Scope::Global)
                .unwrap();
        }
        assert_eq!(
            list.add("Ciphers", "x", Scope::Global),
            Err("At most 64 options".into())
        );
        let first = Slot {
            setting: 0,
            value: 0,
        };
        assert!(list.replace(first, "Ciphers", "x", Scope::Global).is_ok());
    }

    /// The row for one option works on its first value and keeps the others.
    #[test]
    fn a_row_sets_the_first_value() {
        let mut list = options(&[("identityfile", "~/a"), ("IdentityFile", "~/b")]);
        list.set_first(KEY_FILE, Some("~/c")).unwrap();
        assert_eq!(
            listed(&list),
            [("identityfile", "~/c"), ("identityfile", "~/b")]
        );
        list.set_first(KEY_FILE, None).unwrap();
        assert_eq!(list.first(KEY_FILE), Some("~/b"));
        list.set_first(KEY_FILE, None).unwrap();
        list.set_first(KEY_FILE, None).unwrap();
        assert_eq!(list, Options::default());
        list.set_first(JUMP_HOST, Some("bastion")).unwrap();
        assert_eq!(listed(&list), [("ProxyJump", "bastion")]);
        assert!(list.set_first(JUMP_HOST, Some("a\nb")).is_err());
    }

    /// C3: a third of the time, rounded up, three times over.
    #[test]
    fn the_drop_time_is_three_intervals() {
        for (seconds, expected) in [(45, 15), (5, 2), (20, 7), (6, 2), (3600, 1200)] {
            assert_eq!(interval(seconds), expected);
        }
    }

    #[test]
    fn addresses_leave_out_what_is_not_known() {
        for (user, host, port, expected) in [
            (Some("rt"), Some("web1"), Some(22), "rt@web1:22"),
            (None, Some("web1"), None, "web1"),
            (Some("rt"), None, None, "rt@"),
            (None, None, Some(2222), ":2222"),
            (None, Some("fe80::1"), Some(22), "[fe80::1]:22"),
            (None, Some("fe80::1"), None, "fe80::1"),
            (None, None, None, ""),
        ] {
            assert_eq!(address(user, host, port), expected);
        }
    }

    fn config() -> Config {
        Config {
            targets: vec![
                Target {
                    name: "buildbox".into(),
                    host: Some("buildbox.lan".into()),
                    port: Some(2222),
                    user: Some("rt".into()),
                    drop_after: Some(20),
                    options: options(&[
                        ("ProxyJump", "bastion"),
                        ("IdentityFile", "\"~/my key\" # mine"),
                    ]),
                },
                Target {
                    name: "bastion".into(),
                    ..Target::default()
                },
            ],
            options: {
                let mut options = options(&[("Compression", "yes")]);
                options
                    .add("canonicalizehostname", "yes", Scope::Global)
                    .unwrap();
                options
            },
            drop_after: 45,
        }
    }

    /// The file as the specification draws it, for `ssh` reading it once.
    #[test]
    fn the_file_holds_the_four_parts_in_order() {
        let text = config()
            .generate(
                Some(Path::new("/home/r t/.ssh/config")),
                Some(Path::new("/etc/ssh/ssh_config")),
                Place::First,
            )
            .unwrap();
        assert_eq!(
            String::from_utf8(text.bytes).unwrap(),
            "\
Host buildbox
    HostName buildbox.lan
    Port 2222
    User rt
    ServerAliveInterval 7
    ServerAliveCountMax 3
    IdentityFile \"~/my key\" # mine
    ProxyJump bastion
Host bastion
Host *
Include \"/home/r t/.ssh/config\"
Host *
Include \"/etc/ssh/ssh_config\"
Host *
    canonicalizehostname yes
    Compression yes
    ServerAliveInterval 15
    ServerAliveCountMax 3
    ConnectTimeout 15
"
        );
    }

    /// For `ssh` reading it twice, the Global options come last in the second
    /// reading, except those that `ssh` needs between the two.
    #[test]
    fn global_options_wait_for_the_second_reading() {
        let text = config().generate(None, None, Place::Final).unwrap();
        let text = String::from_utf8(text.bytes).unwrap();
        assert_eq!(
            text.split_once("Host bastion\n").unwrap().1,
            "\
Host *
    canonicalizehostname yes
Match final all
    Compression yes
    ServerAliveInterval 15
    ServerAliveCountMax 3
    ConnectTimeout 15
"
        );
    }

    /// Each line of the file is known by the row it came from.
    #[test]
    fn every_line_has_its_origin() {
        let config = config();
        for place in [Place::First, Place::Final] {
            let text = config.generate(Some(Path::new("/u")), None, place).unwrap();
            let lines = String::from_utf8(text.bytes).unwrap();
            assert_eq!(lines.lines().count(), text.origins.len());
            for (line, origin) in lines.lines().zip(text.origins) {
                let Some(origin) = origin else {
                    assert!(
                        ["Host *", "Match final", "Include", "ConnectTimeout"]
                            .iter()
                            .any(|start| line.trim_start().starts_with(start)),
                        "{line}"
                    );
                    continue;
                };
                let target = origin
                    .target
                    .as_ref()
                    .map(|name| config.targets.iter().find(|t| t.name == *name).unwrap());
                let expected = match origin.part {
                    Part::Whole => format!("Host {}", target.unwrap().name),
                    Part::Host => "HostName buildbox.lan".into(),
                    Part::Port => "Port 2222".into(),
                    Part::User => "User rt".into(),
                    Part::DropAfter => "ServerAlive".into(),
                    Part::Option(slot) => {
                        let list = target.map_or(&config.options, |target| &target.options);
                        let (key, value) = list.at(slot).unwrap();
                        format!("{key} {value}")
                    }
                };
                assert!(
                    line.trim_start().starts_with(&expected),
                    "{line}: {expected}"
                );
            }
        }
    }

    /// An ssh config whose path `ssh` would read as something else is refused.
    #[test]
    fn a_path_with_a_special_meaning_is_not_included() {
        for path in [
            "/a*b", "/a?b", "/a[b", "/a\"b", "/a\\b", "/a%b", "/a$b", "/a\nb",
        ] {
            let error = Config::default()
                .generate(Some(Path::new(path)), None, Place::First)
                .unwrap_err();
            assert!(
                error.starts_with(&format!("ssh cannot include {path}: its name holds")),
                "{error}"
            );
        }
    }

    /// `StdinNull` and `ForkAfterAuthentication` are unknown before 8.7, and
    /// an unknown option stops `ssh`.
    #[test]
    fn newer_options_are_for_newer_versions() {
        let given = |version| fixed(version).collect::<Vec<_>>().join(" ");
        let old = given(Version::new(8, 5));
        assert_eq!(
            old,
            "-o RemoteCommand=none -o RequestTTY=no -o EscapeChar=none \
             -o ClearAllForwardings=yes -o ForwardX11=no -o ForwardAgent=no \
             -o PermitLocalCommand=no -o LogLevel=DEBUG1 -o LogVerbose=none"
        );
        for version in [Version::new(8, 7), Version::new(9, 0), Version::new(10, 2)] {
            assert_eq!(
                given(version),
                format!("{old} -o StdinNull=no -o ForkAfterAuthentication=no")
            );
        }
    }
}
