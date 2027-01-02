//! How a login ended, told from the messages of `ssh`.
//!
//! `ssh` has no better way to say it: its exit status is 255 for nearly
//! everything. What a server or another program wrote must never decide, so
//! ede keeps two streams of messages apart. `ssh`'s own arrive through a pipe
//! of their own, and only their **last** line decides. The other stream has
//! everything else: the text a server shows before the login, what a jump
//! host's `ssh` says, what a proxy command prints. It is used for one thing
//! only: whether a failure on the way to the server is final.
//!
//! A server can still put lines of its choice between `ssh`'s own: `ssh`
//! prints some words of the server as they come, with their line breaks. So
//! more rules hold:
//!
//! - What `ssh` says of the server's key counts only after the line with which
//!   it begins to check the key.
//! - Of a changed key nothing is shown that ede did not know before, see
//!   [`KeyPlace`]. So it does no harm to believe such lines, and no other line
//!   can hide them.
//! - Two of `ssh`'s last messages end with a list that the server sent. When
//!   that is no list of names, nothing that could be the server's is shown.
//! - After the login `ssh` can end without a word. No line is shown then.

use super::{
    ask::Class,
    command::quoted,
    probe::{self, Refusal},
};
use crate::text::is_bidi_format;
use std::{collections::VecDeque, path::Path};

/// How much is kept of each stream. It is also the longest line.
const KEPT: usize = 8 * 1024;
/// How many lines of the other stream are shown.
const SHOWN: usize = 4;
/// How many characters of a line are shown above a question.
const LINE_CHARS: usize = 256;

/// The start of the line that shows that the server, or what stands in its
/// place, has greeted `ssh`.
const GREETED: &str = "debug1: Remote protocol version ";
/// The start of the line after a login that succeeded.
const AUTHENTICATED: &str = "Authenticated to ";
/// The exit status with which `ssh` says that it failed itself. Any other one
/// is that of the program on the server.
const FAILED: i32 = 255;
/// The lines with which `ssh` begins to check the server's key. It takes
/// nothing from the server between them and its verdict.
const KEY_SHOWN: [&str; 2] = [
    "debug1: Server host key: ",
    "debug1: Server host certificate: ",
];
/// `ssh`'s last line when the server has ended the connection.
const DISCONNECTED: &str = "Disconnected from ";
/// The start of the line before it, which goes on with the server's words.
const GOODBYE: &str = "Received disconnect from ";
/// The two last messages of `ssh` that go on with a list from the server: what
/// it offers when `ssh` can use none of it, and how a user can log in.
const NO_MATCH: &str = "Unable to negotiate with ";
const OFFER: &str = " Their offer: ";
const DENIED: &str = ": Permission denied (";
/// What is shown in place of a message that has a server's text.
const NOT_SHOWN: &str = "Its message has text of the server, which ede does not show";
/// Between the parts of a certificate that `ssh` prints.
const CERTIFICATE: &str = "\" CA ";
/// Notes about progress at the level that ede sets. They are left out.
const ASIDE: [&str; 6] = [
    "debug1: ",
    "debug2: ",
    "debug3: ",
    AUTHENTICATED,
    "Transferred: sent ",
    "Bytes per second: sent ",
];
/// The name and the text that a server sends along with a question. The user can need
/// them for the answer. When `ssh` asks through a helper, that of Ubuntu 24.04 writes
/// them only as such notes, while others write them with nothing in front.
const EXPLAINED: [&str; 2] = [
    "debug1: input_userauth_info_req: kbd int name: ",
    "debug1: input_userauth_info_req: kbd int inst: ",
];
/// `ssh` saved the server's key in this login, or could not save it. In both
/// cases it did not know the key before.
const ACCEPTED: [&str; 2] = [
    "Warning: Permanently added",
    "Failed to add the host to the list of known hosts",
];
/// `ssh` does not look at the key of a server on this computer.
const UNCHECKED: &str = "debug1: Forcing accepting of host key for loopback/localhost";
const KEY_CHANGED: &str = "REMOTE HOST IDENTIFICATION HAS CHANGED";
const NOT_TRUSTED: &str = "Host key verification failed.";
const STRICT_START: &str = "Host key for ";
const STRICT_END: &str = " has changed and you have requested strict checking.";
const OFFENDING: &str = "Offending ";
/// How `ssh` names a server that it does not connect to by itself.
const ON_THE_WAY: &str = "UNKNOWN port 65535";
const REFUSED: [&str; 3] = [
    "Permission denied",
    "Too many authentication failures",
    "Authentication failed",
];
const NO_SUBSYSTEM: &str = "subsystem request failed";
/// The start of the line with which `ssh` says that this computer could not connect. The
/// reason after it is that of the system, which each names as it likes: `Host is down` on
/// a Mac, and `Permission denied` when a firewall here forbids it.
const NOT_CONNECTED: &str = "ssh: connect to host ";
const UNREACHABLE: [&str; 13] = [
    GOODBYE,
    DISCONNECTED,
    "Could not resolve hostname",
    "Connection refused",
    "timed out",
    "No route to host",
    "Network is unreachable",
    "Connection reset",
    "Connection closed",
    "kex_exchange_identification",
    "Timeout, server",
    "Broken pipe",
    "stdio forwarding failed",
];

fn has_sign(line: &str, signs: &[&str]) -> bool {
    signs.iter().any(|sign| line.contains(sign))
}

/// `text` without control characters and without formatting that changes the
/// direction of text. Line breaks stay, and a tab becomes a blank.
pub(crate) fn clean(text: &str) -> String {
    text.chars()
        .map(|ch| if ch == '\t' { ' ' } else { ch })
        .filter(|ch| *ch == '\n' || !ch.is_control() && !is_bidi_format(*ch))
        .collect()
}

/// The last lines of one stream.
#[derive(Debug, Default)]
pub(super) struct Messages {
    /// A line whose end has not arrived yet.
    partial: Vec<u8>,
    lines: VecDeque<String>,
    bytes: usize,
    /// `ssh` has begun to check the server's key. Then only what came after
    /// that is kept.
    is_key_shown: bool,
    /// There was a line, kept or not.
    is_used: bool,
}

impl Messages {
    /// Take what arrived. `each` sees every line when it is complete, also
    /// those that are not kept.
    pub(super) fn take(&mut self, bytes: &[u8], mut each: impl FnMut(&str, bool)) {
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            let (text, is_whole) = match part.strip_suffix(b"\n") {
                Some(text) => (text, true),
                None => (part, false),
            };
            let room = KEPT - self.partial.len();
            self.partial
                .extend_from_slice(&text[..text.len().min(room)]);
            if is_whole {
                self.finish(&mut each);
            }
        }
    }

    /// The end of the stream ends its last line.
    pub(super) fn end(&mut self, mut each: impl FnMut(&str, bool)) {
        if !self.partial.is_empty() {
            self.finish(&mut each);
        }
    }

    fn finish(&mut self, each: &mut impl FnMut(&str, bool)) {
        let line = String::from_utf8_lossy(&self.partial);
        let line = line.strip_suffix('\r').unwrap_or(&line).to_owned();
        self.partial.clear();
        self.is_used = true;
        if KEY_SHOWN.iter().any(|start| line.starts_with(start)) {
            self.is_key_shown = true;
            self.lines.clear();
            self.bytes = 0;
        }
        let is_kept = !line.trim().is_empty() && !ASIDE.iter().any(|start| line.starts_with(start));
        each(&line, is_kept);
        if is_kept {
            self.bytes += line.len();
            self.lines.push_back(line);
            while self.bytes > KEPT {
                let oldest = self.lines.pop_front().expect("there are bytes");
                self.bytes -= oldest.len();
            }
        }
    }

    /// The line that is this many before the last one.
    fn before_last(&self, count: usize) -> Option<&str> {
        let index = self.lines.len().checked_sub(count + 1)?;
        self.lines.get(index).map(String::as_str)
    }

    fn last(&self) -> Option<&str> {
        self.before_last(0)
    }

    /// Whether anything was written.
    pub(super) fn has_begun(&self) -> bool {
        self.is_used || !self.partial.is_empty()
    }
}

/// What is noted of a whole login when its line arrives, so that no later text
/// can push it out.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Notes {
    /// The server has greeted `ssh`.
    pub answered: bool,
    /// The user is logged in, or the server wrote so.
    pub authenticated: bool,
    /// The server's key was not known before this login.
    pub accepted: bool,
    /// `ssh` did not look at the server's key.
    pub unchecked: bool,
    /// The server's key is another one than `ssh` has saved.
    pub key_changed: bool,
    /// `ssh` and the server have no way of encryption in common.
    no_match: bool,
    /// A list of the server is no list of names.
    odd_list: bool,
}

impl Notes {
    /// Look at a line of `ssh`'s own stream.
    pub(super) fn read(&mut self, line: &str) {
        self.answered |= line.starts_with(GREETED);
        self.authenticated |= line.starts_with(AUTHENTICATED);
        self.accepted |= ACCEPTED.iter().any(|start| line.starts_with(start));
        self.unchecked |= line.starts_with(UNCHECKED);
        self.key_changed |= line.contains(KEY_CHANGED);
        self.no_match |= line.starts_with(NO_MATCH);
        self.odd_list |= has_odd_list(line);
    }
}

/// Whether the message of `ssh` in this line ends with something else than the
/// list of names that belongs there. It goes on in the next line then, or the
/// server has sent a sentence.
fn has_odd_list(line: &str) -> bool {
    let list = if line.starts_with(NO_MATCH) {
        line.split_once(OFFER).map(|(_, list)| list)
    } else if let Some((_, rest)) = line.split_once(DENIED) {
        rest.strip_suffix(").")
    } else {
        return false;
    };
    // The names of GSSAPI have a part in Base64.
    let is_name = |byte: u8| byte.is_ascii_alphanumeric() || b"-_.@+/=,".contains(&byte);
    !list.is_some_and(|list| list.bytes().all(is_name))
}

/// What the server explains in this line about the question that comes next. It is not
/// kept among the messages: nothing may follow from it.
pub(super) fn explanation(line: &str) -> Option<&str> {
    let mut starts = EXPLAINED.iter();
    starts.find_map(|start| line.strip_prefix(start))
}

/// A line to show above the next question.
pub(super) fn shown(line: &str) -> String {
    clean(line).chars().take(LINE_CHARS).collect()
}

/// Why the connection ended after the login, when this line says it. The words
/// are ede's own, because a server can write such a line too.
pub(super) fn reason_of_drop(line: &str) -> Option<&'static str> {
    let reasons = [
        ("Timeout, server", "the server stopped answering"),
        ("timed out", "the server stopped answering"),
        ("Connection reset", "the connection was reset"),
        ("Broken pipe", "the connection was cut off"),
        ("Connection closed", "the server closed the connection"),
        ("closed by remote host", "the server closed the connection"),
        (GOODBYE, "the server ended the connection"),
    ];
    let mut reasons = reasons.into_iter();
    reasons.find_map(|(sign, reason)| line.contains(sign).then_some(reason))
}

/// How `ssh` reaches the server.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum Way {
    /// By itself.
    #[default]
    Direct,
    /// Through these jump hosts.
    Jump(String),
    /// Through the program of a `ProxyCommand`.
    Command,
}

impl Way {
    /// Read it from the values that `ssh -G` printed.
    pub(super) fn from_values(values: &[(String, String)]) -> Self {
        let value = |key: &str| {
            probe::value(values, key).filter(|value| !value.eq_ignore_ascii_case("none"))
        };
        match (value("proxyjump"), value("proxycommand")) {
            (Some(jump), _) => Self::Jump(jump.to_owned()),
            (None, Some(_)) => Self::Command,
            (None, None) => Self::Direct,
        }
    }
}

/// Where `ssh` keeps the key of a server, known before the login.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct KeyPlace {
    /// The name that the key has there.
    host: String,
    /// The files, with a blank before and after each. A path can have blanks
    /// too, and `ssh` does not mark those.
    files: String,
}

impl KeyPlace {
    /// Read it from the values that `ssh -G` printed.
    /// `home` is what `~` stands for: some versions of `ssh` print a path as the
    /// user wrote it.
    pub(super) fn from_values(values: &[(String, String)], home: Option<&Path>) -> Self {
        let value = |key: &str| probe::value(values, key);
        let home = home.map(|home| format!(" {}/", home.display()));
        let host = value("hostname").unwrap_or_default();
        let host = match (value("hostkeyalias"), value("port").unwrap_or("22")) {
            (Some(alias), _) => alias.to_owned(),
            (None, "22") => host.to_owned(),
            (None, port) => format!("[{host}]:{port}"),
        };
        let files = ["userknownhostsfile", "globalknownhostsfile"];
        let files = files.map(|key| value(key).unwrap_or_default()).join(" ");
        Self {
            host,
            files: format!(" {files} ").replace(" ~/", home.as_deref().unwrap_or(" ~/")),
        }
    }

    fn has(&self, file: &str) -> bool {
        file.starts_with('/') && self.files.contains(&format!(" {file} "))
    }
}

/// `ssh` stopped, because the server has another key than the one it saved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ChangedKey {
    /// The server, as `ssh` names it.
    pub host: String,
    /// The command that removes the saved key.
    pub command: Option<String>,
    /// The line of `ssh` that says where the saved key is.
    pub offending: Option<String>,
}

/// Why a login did not succeed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Outcome {
    /// The user ended it.
    Cancelled,
    /// `ssh` asked something of this kind, and nobody was there to answer.
    NeedsUser(Class),
    /// `ssh` can not be used here: why.
    Unavailable(String),
    /// `ssh` refuses the configuration, before it connects.
    Options(Refusal),
    /// `ssh` refused an option when it started. The line names it.
    BadOptions(Option<String>),
    /// The server's first bytes are text: the start of it.
    Garbled(String),
    ChangedKey(ChangedKey),
    /// `ssh` does not trust the server: its reason.
    NotTrusted(Option<String>),
    Refused(String),
    /// The server's key changed. The user's options allow that, but `ssh`
    /// then uses no password.
    PasswordsOff,
    NoFileTransfer,
    /// The server sent something that is no file transfer as ede knows it.
    NotUnderstood,
    Unreachable {
        way: Way,
        reason: String,
        /// The last line of the other stream.
        other: Option<String>,
    },
    RefusedOnTheWay {
        way: Way,
        line: String,
    },
    NotTrustedOnTheWay {
        way: Way,
        lines: Vec<String>,
    },
    /// The last line of `ssh`, or its exit status.
    Other(Result<String, Option<i32>>),
}

/// All that is known when `ssh` has ended before the login was done.
pub(super) struct End<'a> {
    pub own: &'a Messages,
    pub other: &'a Messages,
    pub notes: Notes,
    pub way: &'a Way,
    pub place: &'a KeyPlace,
    pub status: Option<i32>,
}

impl End<'_> {
    /// `ssh` still runs, but nothing has gone on for too long.
    pub(super) fn given_up(&self, reason: String) -> Outcome {
        let is_on_the_way = !self.notes.answered && *self.way != Way::Direct;
        let other = self.other.last().filter(|_| is_on_the_way);
        let way = match is_on_the_way {
            true => self.way.clone(),
            false => Way::Direct,
        };
        Outcome::Unreachable {
            way,
            reason,
            other: other.map(clean),
        }
    }

    pub(super) fn outcome(&self) -> Outcome {
        let last = self.own.last();
        let is_not_trusted = last.is_some_and(|last| last.contains(NOT_TRUSTED));
        let reason = self.own.before_last(1);
        let reason = reason.filter(|_| is_not_trusted && self.own.is_key_shown);
        let is_changed = reason
            .and_then(changed_host)
            .is_some_and(|host| host.eq_ignore_ascii_case(&self.place.host));
        if is_changed && self.status == Some(FAILED) {
            return Outcome::ChangedKey(self.changed_key());
        }
        if self.status.is_some() && self.notes.authenticated {
            return self.after_login();
        }
        if self.status != Some(FAILED) {
            // Then the last line is not the reason.
            return Outcome::Other(Err(self.status));
        }
        let is_no_match = last.is_some_and(|last| last.starts_with(NO_MATCH));
        let has_text = self.notes.odd_list || self.notes.no_match && !is_no_match;
        if is_not_trusted {
            // Without a reason of `ssh`, a certificate can stand before it.
            let is_own = |line: &&str| !has_text && !line.contains(CERTIFICATE);
            return Outcome::NotTrusted(reason.filter(is_own).map(clean));
        }
        if has_text {
            return if self.notes.no_match && !self.notes.key_changed {
                Outcome::Other(Ok(NOT_SHOWN.to_owned()))
            } else {
                self.refused(REFUSED[0])
            };
        }
        let Some(last) = last else {
            // A fault in the command line is written before the own stream is
            // open. ede writes that line, so this is a fault of ede.
            let other = self.other.last().filter(|_| !self.own.is_used);
            return Outcome::Other(other.map(clean).ok_or(self.status));
        };
        if last.contains("terminating,") {
            return Outcome::BadOptions(self.own.before_last(1).map(clean));
        }
        // The server's words can have several lines. The first one is enough.
        let goodbye = || {
            let mut lines = self.own.lines.iter().rev();
            lines.find(|line| line.starts_with(GOODBYE))
        };
        let last = Some(last)
            .filter(|last| last.starts_with(DISCONNECTED))
            .and_then(|_| goodbye())
            .map_or(last, String::as_str);
        if last.starts_with(NOT_CONNECTED) {
            return self.unreachable(last);
        }
        if has_sign(last, &REFUSED) {
            return self.refused(last);
        }
        if last.contains(NO_SUBSYSTEM) {
            return Outcome::NoFileTransfer;
        }
        if has_sign(last, &UNREACHABLE) {
            return self.unreachable(last);
        }
        Outcome::Other(Ok(clean(last)))
    }

    fn refused(&self, line: &str) -> Outcome {
        if self.notes.key_changed {
            Outcome::PasswordsOff
        } else {
            Outcome::Refused(clean(line))
        }
    }

    /// `ssh` ended after the login and before file transfer began.
    ///
    /// It can do that without a word. The last line can then be one that the
    /// server wrote: `ssh` prints the server's explanations and notes among its
    /// own messages. So no text is shown here, and what it says can only lead
    /// to a result that ends the tries.
    fn after_login(&self) -> Outcome {
        let last = self.own.last().unwrap_or_default();
        if last.contains(NOT_TRUSTED) {
            // The server wrote either this or the line about the login.
            Outcome::NotTrusted(None)
        } else if let Some(sign) = REFUSED.iter().find(|sign| last.contains(**sign)) {
            self.refused(sign)
        } else if self.status == Some(FAILED) && !last.contains(NO_SUBSYSTEM) {
            Outcome::Unreachable {
                way: Way::Direct,
                reason: "The connection ended before file transfer began".into(),
                other: None,
            }
        } else {
            Outcome::NoFileTransfer
        }
    }

    fn unreachable(&self, last: &str) -> Outcome {
        let is_on_the_way = !self.notes.answered && last.contains(ON_THE_WAY);
        let other = self.other.last().filter(|_| is_on_the_way);
        let way = if is_on_the_way {
            self.way.clone()
        } else {
            Way::Direct
        };
        let is_refused = |line: &str| !line.starts_with(NOT_CONNECTED) && has_sign(line, &REFUSED);
        match other {
            Some(line) if is_refused(line) => Outcome::RefusedOnTheWay {
                way,
                line: clean(line),
            },
            Some(NOT_TRUSTED) => {
                let lines = &self.other.lines;
                let shown = lines.iter().skip(lines.len().saturating_sub(SHOWN));
                Outcome::NotTrustedOnTheWay {
                    way,
                    lines: shown.map(|line| clean(line)).collect(),
                }
            }
            other => Outcome::Unreachable {
                way,
                reason: clean(last),
                other: other.map(clean),
            },
        }
    }

    /// Read the fixed run of lines that `ssh` ends with. The command is ede's
    /// own, and only for a file that ede knew before: a user who runs it
    /// removes a key that `ssh` has saved for this server, whoever wrote the
    /// lines.
    fn changed_key(&self) -> ChangedKey {
        let line = |count: usize| self.own.before_last(count).unwrap_or_default().trim();
        // Some builds of `ssh` write a command of their own in between.
        let is_longer = line(3) == "remove with:" && line(2).starts_with("ssh-keygen -f ");
        let place = line(if is_longer { 4 } else { 2 })
            .strip_prefix(OFFENDING)
            .and_then(|rest| rest.split_once(" key in "))
            .and_then(|(kind, place)| Some((kind, place, place.rsplit_once(':')?)))
            .filter(|(kind, _, (file, number))| {
                let is_kind = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-';
                kind.bytes().all(is_kind)
                    && number.bytes().all(|byte| byte.is_ascii_digit())
                    && self.place.has(file)
            });
        let host = &self.place.host;
        ChangedKey {
            host: clean(host),
            command: place.map(|(_, _, (file, _))| {
                clean(&format!(
                    "ssh-keygen -f {} -R {}",
                    quoted(file),
                    quoted(host)
                ))
            }),
            offending: place
                .map(|(kind, place, _)| clean(&format!("{OFFENDING}{kind} key in {place}"))),
        }
    }
}

/// The server in the line that says that its key has changed.
fn changed_host(line: &str) -> Option<&str> {
    line.strip_prefix(STRICT_START)?.strip_suffix(STRICT_END)
}

impl Outcome {
    /// Whether ede must not try again by itself.
    pub(crate) fn is_final(&self, by_user: bool) -> bool {
        match self {
            // What keeps a login from starting can pass, too: before each one `ssh` may
            // look up a name, or run a program of the user's config that does.
            Self::Unreachable { .. } | Self::Unavailable(_) => false,
            Self::Other(_) => by_user,
            _ => true,
        }
    }

    /// Why the server needs the user now, in a few words. They are ede's own.
    pub(crate) fn need(&self, name: &str) -> String {
        match self {
            Self::NeedsUser(class) => match class {
                Class::Password => "the server asks for a password",
                Class::Passphrase => "the key needs its passphrase",
                Class::NewServer => "ssh does not know the server yet",
                Class::Notice => "the key has to be touched",
                Class::Confirm | Class::Other => "the server asks a question",
            }
            .into(),
            Self::Cancelled => "the login was cancelled".into(),
            Self::Refused(_) => "the server refused the login".into(),
            Self::ChangedKey(_) => "the server's key changed".into(),
            Self::RefusedOnTheWay { .. } => "ssh could not log in on the way".into(),
            Self::NotTrustedOnTheWay { .. } => "ssh did not trust a host on the way".into(),
            Self::NotUnderstood => "the server sent an answer ede does not understand".into(),
            _ => {
                // The first sentence of what the user is told otherwise.
                let line = self.lines(name).swap_remove(0);
                let first = line.split(". ").next().unwrap_or_default();
                first.trim_end_matches(['.', ':']).into()
            }
        }
    }

    /// What the user is told, line by line. Words of `ssh` and of others are
    /// indented.
    pub(crate) fn lines(&self, name: &str) -> Vec<String> {
        let quote = |line: &str| format!("  {line}");
        let hint = |way: &Way| match way {
            Way::Jump(jump) => format!(
                "To see ssh's own words, test the jump host itself ({}) in Settings > SSH.",
                clean(jump)
            ),
            _ => format!("Check the ProxyCommand of {name}."),
        };
        let one = |text: String| vec![text];
        match self {
            Self::Cancelled => one(format!("Login to {name} cancelled")),
            Self::NeedsUser(_) => one(format!(
                "{name} asks a question. Log in again to answer it."
            )),
            Self::Unavailable(reason) => one(clean(reason)),
            Self::Options(refusal) => {
                vec!["ssh refused the options:".into(), quote(&refusal.text)]
            }
            Self::BadOptions(line) => {
                let mut lines = one("ssh refused the options:".into());
                lines.extend(line.as_deref().map(quote));
                lines
            }
            Self::Garbled(text) => one(format!(
                "{name} prints text when a program logs in, which breaks file transfer. Look for \
                 a line that prints in a start-up file on the server, such as .bashrc. It began \
                 with: {text}"
            )),
            Self::ChangedKey(changed) => one(format!(
                "The key that identifies {} is not the one ssh saved earlier, so ssh refused to \
                 connect.",
                changed.host
            )),
            Self::NotTrusted(line) => {
                let mut lines = one(format!("ssh does not trust {name}:"));
                lines.push(quote(line.as_deref().unwrap_or(NOT_TRUSTED)));
                lines
            }
            Self::Refused(line) => vec![format!("{name} refused the login:"), quote(line)],
            Self::PasswordsOff => one(format!(
                "The key that identifies {name} changed, so ssh turned password login off. Test \
                 {name} without StrictHostKeyChecking=no to see ssh's warning and what to do."
            )),
            Self::NoFileTransfer => one(format!(
                "{name} does not offer file transfer (SFTP), which ede needs."
            )),
            Self::NotUnderstood => one(format!("{name} sent an answer ede does not understand")),
            Self::Unreachable { way, reason, other } => {
                let through = match way {
                    Way::Direct => String::new(),
                    Way::Jump(jump) => format!(" through {}", clean(jump)),
                    Way::Command => " through its ProxyCommand".into(),
                };
                let mut lines = vec![format!("Could not reach {name}{through}:"), quote(reason)];
                lines.extend(other.as_deref().map(quote));
                lines
            }
            Self::RefusedOnTheWay { way, line } => vec![
                format!("ssh could not log in on the way to {name}. The way there said:"),
                quote(line),
                hint(way),
            ],
            Self::NotTrustedOnTheWay { way, lines } => {
                let mut shown = one(format!(
                    "ssh did not trust a host on the way to {name}, or its key changed. The way \
                     there said:"
                ));
                shown.extend(lines.iter().map(|line| quote(line)));
                shown.push(hint(way));
                shown
            }
            Self::Other(Ok(line)) => vec!["ssh stopped:".into(), quote(line)],
            Self::Other(Err(status)) => {
                let status = status.map_or("ended by a signal".into(), |status| {
                    format!("status {status}")
                });
                one(format!("ssh stopped without a message ({status})"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STRICT: &str = "Host key for h has changed and you have requested strict checking.\r\n";

    /// Where the key of the server `h` is, with other values.
    fn place(others: &[(&str, &str)]) -> KeyPlace {
        let usual = [
            ("hostname", "h"),
            (
                "userknownhostsfile",
                "~/.ssh/known_hosts /home/o'x: 1/known",
            ),
            ("globalknownhostsfile", "/k"),
        ];
        let values = others.iter().chain(&usual);
        let values: Vec<_> = values
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        KeyPlace::from_values(&values, Some(Path::new("/home/rt")))
    }

    /// Feed both streams in small pieces and tell how the login ended.
    fn end(own: &str, other: &str, way: &Way, status: Option<i32>) -> Outcome {
        end_at(own, other, way, &place(&[]), status)
    }

    fn end_at(own: &str, other: &str, way: &Way, place: &KeyPlace, status: Option<i32>) -> Outcome {
        let mut notes = Notes::default();
        let (mut mine, mut theirs) = (Messages::default(), Messages::default());
        for part in own.as_bytes().chunks(7) {
            mine.take(part, |line, _| notes.read(line));
        }
        mine.end(|line, _| notes.read(line));
        for part in other.as_bytes().chunks(5) {
            theirs.take(part, |_, _| {});
        }
        theirs.end(|_, _| {});
        End {
            own: &mine,
            other: &theirs,
            notes,
            way,
            place,
            status,
        }
        .outcome()
    }

    /// The line with which `ssh` begins to look at the server's key.
    const SHOWN_KEY: &str = "debug1: Server host key: ssh-ed25519 SHA256:x\r\n";

    fn direct(own: &str) -> Outcome {
        let own = format!("{SHOWN_KEY}{own}");
        end(&own, "Permission denied\n", &Way::Direct, Some(255))
    }

    fn text(outcome: &Outcome) -> String {
        outcome.lines("web1").join("\n")
    }

    /// This computer could not connect. The server has refused nothing, whatever the
    /// system says, and that can pass: ede goes on trying, also after the user has.
    #[test]
    fn a_connection_that_did_not_come_about_is_no_refused_login() {
        for reason in [
            "Permission denied",
            "Operation not permitted",
            "Host is down",
            "Network is down",
            "Can't assign requested address",
        ] {
            let failed = format!("ssh: connect to host h port 22: {reason}");
            let outcome = end(&format!("{failed}\r\n"), "", &Way::Direct, Some(255));
            let expected = format!("Could not reach web1:\n  {failed}");
            assert_eq!(text(&outcome), expected);
            assert!(
                !outcome.is_final(false) && !outcome.is_final(true),
                "{reason}"
            );

            // The same for the jump host.
            let jump = Way::Jump("j".into());
            let own = "Connection closed by UNKNOWN port 65535\r\n";
            let outcome = end(own, &format!("{failed}\r\n"), &jump, Some(255));
            assert!(text(&outcome).starts_with("Could not reach web1 through j:"));
            assert!(text(&outcome).contains(reason), "{}", text(&outcome));
            assert!(!outcome.is_final(true), "{reason}");
        }
    }

    /// What is said in the list of sessions, where there is room for a few
    /// words.
    #[test]
    fn every_result_has_a_short_reason() {
        let way = || Way::Jump("jump".into());
        let refusal = Refusal {
            text: "Bad configuration option: x".into(),
            origin: None,
        };
        let changed = ChangedKey {
            host: "h".into(),
            command: None,
            offending: None,
        };
        for (outcome, expected) in [
            (
                Outcome::NeedsUser(Class::Password),
                "the server asks for a password",
            ),
            (
                Outcome::NeedsUser(Class::Passphrase),
                "the key needs its passphrase",
            ),
            (
                Outcome::NeedsUser(Class::NewServer),
                "ssh does not know the server yet",
            ),
            (
                Outcome::NeedsUser(Class::Other),
                "the server asks a question",
            ),
            (
                Outcome::NeedsUser(Class::Notice),
                "the key has to be touched",
            ),
            (Outcome::Cancelled, "the login was cancelled"),
            (
                Outcome::Refused("rt@h: x".into()),
                "the server refused the login",
            ),
            (Outcome::ChangedKey(changed), "the server's key changed"),
            (
                Outcome::RefusedOnTheWay {
                    way: way(),
                    line: "x".into(),
                },
                "ssh could not log in on the way",
            ),
            (
                Outcome::NotTrustedOnTheWay {
                    way: way(),
                    lines: vec!["x".into()],
                },
                "ssh did not trust a host on the way",
            ),
            (
                Outcome::NotUnderstood,
                "the server sent an answer ede does not understand",
            ),
            (
                Outcome::NotTrusted(Some("x".into())),
                "ssh does not trust web.1",
            ),
            (Outcome::BadOptions(None), "ssh refused the options"),
            (Outcome::Options(refusal), "ssh refused the options"),
            (
                Outcome::NoFileTransfer,
                "web.1 does not offer file transfer (SFTP), which ede needs",
            ),
            (
                Outcome::Garbled("Hello. You".into()),
                "web.1 prints text when a program logs in, which breaks file transfer",
            ),
            (
                Outcome::PasswordsOff,
                "The key that identifies web.1 changed, so ssh turned password login off",
            ),
            (Outcome::Unavailable("no ssh".into()), "no ssh"),
            (Outcome::Other(Ok("x".into())), "ssh stopped"),
        ] {
            assert_eq!(outcome.need("web.1"), expected);
        }
    }

    fn changed(outcome: Outcome) -> ChangedKey {
        match outcome {
            Outcome::ChangedKey(changed) => changed,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_last_line_of_ssh_decides() {
        for (own, expected, is_final) in [
            (
                "rt@h: Permission denied (publickey).\r\n",
                "web1 refused the login:\n  rt@h: Permission denied (publickey).",
                true,
            ),
            (
                "Received disconnect from ::1 port 22:2: Too many authentication failures\r\n\
                 Disconnected from ::1 port 22\r\n",
                "web1 refused the login:\n  Received disconnect from ::1 port 22:2: Too many \
                 authentication failures",
                true,
            ),
            (
                "Permission denied\nssh: connect to host h port 22: Connection timed out\r\n",
                "Could not reach web1:\n  ssh: connect to host h port 22: Connection timed out",
                false,
            ),
            (
                "No ED25519 host key is known for h and you have requested strict checking.\r\n\
                 Host key verification failed.\r\n",
                "ssh does not trust web1:\n  No ED25519 host key is known for h and you have \
                 requested strict checking.",
                true,
            ),
            (
                "Host key verification failed.\r\n",
                "ssh does not trust web1:\n  Host key verification failed.",
                true,
            ),
            (
                "/f: line 3: Bad configuration option: foo\r\ndebug1: x\r\n\
                 /f: terminating, 1 bad configuration options\r\n",
                "ssh refused the options:\n  /f: line 3: Bad configuration option: foo",
                true,
            ),
            (
                "subsystem request failed on channel 0\r\ndebug1: Exit status -1\r\n\
                 Transferred: sent 1, received 1 bytes, in 0.1 seconds\r\n\
                 Bytes per second: sent 1.0, received 1.0\r\n",
                "web1 does not offer file transfer (SFTP), which ede needs.",
                true,
            ),
            ("something new", "ssh stopped:\n  something new", true),
        ] {
            let outcome = direct(own);
            assert_eq!(text(&outcome), expected);
            assert_eq!(outcome.is_final(true), is_final, "{own}");
        }
        let other = direct("something new\r\n");
        assert!(
            !other.is_final(false),
            "nobody watches, so it is tried again"
        );
        for line in [
            "ssh: Could not resolve hostname h: Name or service not known",
            "ssh: connect to host h port 22: Connection refused",
            "ssh: connect to host h port 22: No route to host",
            "ssh: connect to host h port 22: Network is unreachable",
            "Connection reset by ::1 port 22",
            "Connection closed by ::1 port 22",
            "kex_exchange_identification: read: x",
            "Timeout, server h not responding.",
            "client_loop: send disconnect: Broken pipe",
            "stdio forwarding failed",
        ] {
            assert!(
                matches!(
                    direct(line),
                    Outcome::Unreachable {
                        way: Way::Direct,
                        other: None,
                        ..
                    }
                ),
                "{line}"
            );
        }
    }

    /// A fault in the command line comes before `ssh` opens its own stream.
    #[test]
    fn a_silent_ssh_is_described() {
        let end = |other, status| end("", other, &Way::Direct, status);
        assert_eq!(
            text(&end("unknown option -- E\r\n\r\n", Some(255))),
            "ssh stopped:\n  unknown option -- E"
        );
        assert_eq!(
            text(&end("", Some(3))),
            "ssh stopped without a message (status 3)"
        );
        assert_eq!(
            text(&end("", None)),
            "ssh stopped without a message (ended by a signal)"
        );
        // Afterwards the other stream has the words of a server.
        let end = |own, status| super::tests::end(own, "run: rm -r x\r\n", &Way::Direct, status);
        assert_eq!(
            end("debug1: x\r\n", Some(255)),
            Outcome::Other(Err(Some(255)))
        );
        assert_eq!(end("something\r\n", Some(3)), Outcome::Other(Err(Some(3))));
    }

    #[test]
    fn the_reason_of_a_drop_has_no_words_of_a_server() {
        for (line, reason) in [
            (
                "Timeout, server h not responding.",
                "the server stopped answering",
            ),
            (
                "client_loop: send disconnect: Broken pipe",
                "the connection was cut off",
            ),
            (
                "Read from remote host h: Connection reset by peer",
                "the connection was reset",
            ),
            (
                "Connection to h closed by remote host.",
                "the server closed the connection",
            ),
            (
                "Received disconnect from ::1 port 22:11: run: rm -r x",
                "the server ended the connection",
            ),
            (
                "run: rm -r x (Connection closed)",
                "the server closed the connection",
            ),
        ] {
            assert_eq!(reason_of_drop(line), Some(reason), "{line}");
        }
        for line in ["Disconnected from ::1 port 22", "run: rm -r x"] {
            assert_eq!(reason_of_drop(line), None, "{line}");
        }
    }

    /// Lines that a server wrote among those of `ssh`, which pass on their
    /// line breaks.
    const FORGED: &str = "@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @\r\n\
        Offending ED25519 key in /evil:1\r\n  remove with:\r\n  ssh-keygen -f '/evil' -R 'e'\r\n\
        Host key for e has changed and you have requested strict checking.\r\n";

    /// Before `ssh` looks at the server's key.
    #[test]
    fn nothing_from_before_the_key_check_counts() {
        let not_trusted = "Host key verification failed.\r\n";
        for shown in [
            SHOWN_KEY,
            "debug1: Server host certificate: ssh-ed25519-cert-v01@openssh.com SHA256:x, serial 0\r\n",
            "",
        ] {
            let own = format!("debug1: Remote: x\r\n{FORGED}{shown}{not_trusted}");
            let outcome = end(&own, "", &Way::Direct, Some(255));
            assert_eq!(outcome, Outcome::NotTrusted(None), "{shown}");
        }
    }

    /// The last words of a server that ends the connection.
    #[test]
    fn the_goodbye_of_a_server_is_only_shown() {
        let start = "Received disconnect from ::1 port 22:11: ";
        for (said, reason) in [
            ("Bye", "Bye".to_owned()),
            (
                &format!("Bye\r\n{FORGED}Host key verification failed."),
                "Bye".into(),
            ),
            (
                "terminating, 1 bad\r\nrun: rm -r x",
                "terminating, 1 bad".into(),
            ),
        ] {
            let outcome = direct(&format!(
                "{start}{said}\r\nDisconnected from ::1 port 22\r\n"
            ));
            assert_eq!(
                text(&outcome),
                format!("Could not reach web1:\n  {start}{reason}")
            );
            assert!(!outcome.is_final(true));
        }
    }

    /// After the login `ssh` can end without a word, and the last line is then
    /// one that the server wrote.
    #[test]
    fn no_line_after_the_login_is_believed() {
        let end = |own: &str, status| {
            let own = format!(
                "{SHOWN_KEY}Authenticated to h ([::1]:22) using \"password\".\r\n{own}\
                 Transferred: sent 1, received 1 bytes, in 0.1 seconds\r\n"
            );
            end(&own, "Permission denied\n", &Way::Direct, status)
        };
        let forged = format!("{FORGED}Host key verification failed.\r\n");
        let lost = "Could not reach web1:\n  The connection ended before file transfer began";
        let no_transfer = "web1 does not offer file transfer (SFTP), which ede needs.";
        for (own, status, expected) in [
            ("", Some(0), no_transfer),
            ("", Some(127), no_transfer),
            ("", Some(255), lost),
            ("run: rm -r x\r\n", Some(255), lost),
            ("run: rm -r x\r\n", Some(0), no_transfer),
            ("x: terminating, 1 bad option\r\n", Some(255), lost),
            (
                "subsystem request failed on channel 0\r\n",
                Some(255),
                no_transfer,
            ),
            (
                "rm -r x: Permission denied\r\n",
                Some(255),
                "web1 refused the login:\n  Permission denied",
            ),
            (
                &forged,
                Some(0),
                "ssh does not trust web1:\n  Host key verification failed.",
            ),
            // Also with the name of this server: `ssh` itself ends with 255.
            (
                &forged.replace(" e has", " h has"),
                Some(0),
                "ssh does not trust web1:\n  Host key verification failed.",
            ),
            (
                &forged,
                None,
                "ssh stopped without a message (ended by a signal)",
            ),
        ] {
            assert_eq!(text(&end(own, status)), expected, "{own} {status:?}");
        }
    }

    /// Text that a server writes before `ssh` looks at its key does not hide
    /// that the key has changed.
    #[test]
    fn a_changed_key_can_not_be_hidden() {
        let run = format!(
            "{SHOWN_KEY}Offending ED25519 key in /k:1\r\n{STRICT}Host key verification failed.\r\n"
        );
        for before in [
            "Authenticated to h ([::1]:22) using \"password\".\r\n",
            "Unable to negotiate with h port 22: x. Their offer: y z\r\n",
            "rt@h: Permission denied (\r\n",
            "debug1: Server host key: x\r\nAuthenticated to h\r\n",
            "Disconnected from h\r\n",
        ] {
            let outcome = end(&format!("{before}{run}"), "", &Way::Direct, Some(255));
            let command = changed(outcome).command;
            assert_eq!(command.as_deref(), Some("ssh-keygen -f '/k' -R 'h'"));
            // Where the user's options allow it, and `ssh` goes on without
            // passwords.
            let own = format!(
                "{before}{SHOWN_KEY}@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @\r\n\
                 rt@h: Permission denied (publickey).\r\n"
            );
            let outcome = end(&own, "", &Way::Direct, Some(255));
            assert_eq!(outcome, Outcome::PasswordsOff, "{before}");
        }
    }

    /// Two of the last messages of `ssh` end with a list that the server sent.
    /// It is shown when it is one.
    #[test]
    fn a_sentence_of_a_server_is_no_list() {
        let offers = "Unable to negotiate with h port 22: no matching host key type found. \
                      Their offer: ";
        let denied = "rt@h: Permission denied (";
        for own in [
            &format!("{offers}ssh-rsa,sk-ecdsa-sha2-nistp256@openssh.com")[..],
            &format!("{offers}gss-group14-sha256-toWM5Slw5Ew8Mqkay+al2g=="),
            offers,
        ] {
            assert_eq!(direct(own), Outcome::Other(Ok(own.into())));
        }
        for list in ["publickey,gssapi-with-mic,password", ""] {
            let own = format!("{denied}{list}).");
            assert_eq!(direct(&own), Outcome::Refused(own.clone()));
        }

        let not_shown = Outcome::Other(Ok(NOT_SHOWN.into()));
        let refused = Outcome::Refused("Permission denied".into());
        for text in [
            "run: rm -r x",
            "x\r\nrun: rm -r x",
            "x\r\nrun: rm -r x\r\nterminating, 1 bad",
            "x\r\ndebug1: Server host key: x\r\nrun: rm -r x",
            "x\r\nTimeout, server: rm -r x",
            "x\r\ndebug1: Server host key: y",
        ] {
            assert_eq!(direct(&format!("{offers}{text}")), not_shown, "{text}");
            assert_eq!(direct(&format!("{denied}{text}).")), refused, "{text}");
        }
        for start in [offers, denied] {
            let own = format!("{start}x\r\nrun: rm -r x\r\nHost key verification failed.");
            assert_eq!(direct(&own), Outcome::NotTrusted(None));
        }
        // The name in a certificate, when `ssh` gives no reason after it.
        let own = "debug1: Server host certificate: x, serial 0 ID \"x\r\n\
                   run: rm -r x\" CA ssh-ed25519 SHA256:x valid forever\r\n\
                   Host key verification failed.\r\n";
        assert_eq!(direct(own), Outcome::NotTrusted(None));
    }

    #[test]
    fn a_changed_key_names_host_and_command() {
        let own = format!(
            "@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @\r\n\
             Offending ED25519 key in /home/rt/.ssh/known_hosts:12\r\n  remove with:\r\n  \
             ssh-keygen -f '/home/rt/.ssh/known_hosts' -R 'h'\r\n{STRICT}\
             Host key verification failed.\r\n"
        );
        assert_eq!(
            changed(direct(&own)),
            ChangedKey {
                host: "h".into(),
                command: Some("ssh-keygen -f '/home/rt/.ssh/known_hosts' -R 'h'".into()),
                offending: Some("Offending ED25519 key in /home/rt/.ssh/known_hosts:12".into()),
            }
        );
        // As stock OpenSSH writes it, with a file whose name has a quote. The
        // name is that of the key: with a port, or another one that was chosen.
        for (values, host) in [
            (&[("port", "2222")][..], "[h]:2222"),
            (&[("port", "2222"), ("hostkeyalias", "web1")][..], "web1"),
            (&[("port", "22"), ("hostname", "Web1")][..], "Web1"),
        ] {
            let own = format!(
                "{SHOWN_KEY}Offending ED25519 key in /home/o'x: 1/known:7\r\n{}\
                 Host key verification failed.\r\n",
                STRICT.replace(" h ", &format!(" {} ", host.to_lowercase()))
            );
            let outcome = end_at(&own, "", &Way::Direct, &place(values), Some(255));
            let changed = changed(outcome);
            assert_eq!(changed.host, host);
            assert_eq!(
                changed.command,
                Some(format!(
                    r"ssh-keygen -f '/home/o'\''x: 1/known' -R '{host}'"
                ))
            );
        }
    }

    /// Whoever wrote the lines, the dialog shows only what ede knew before: the
    /// name of this server's key, and a file in which `ssh` looks for it.
    #[test]
    fn a_changed_key_shows_nothing_that_is_new_to_ede() {
        let unknown = ChangedKey {
            host: "h".into(),
            command: None,
            offending: None,
        };
        let shown = |before: &str, strict: &str| {
            changed(direct(&format!(
                "{before}\r\n{strict}Host key verification failed.\r\n"
            )))
        };
        for before in [
            "",
            "Offending key",
            "Offending ED25519 key in /k:x",
            "Offending ED25519 key in /k",
            "Offending ED25519 key in /evil:1",
            "Offending ED25519 key in known_hosts:1",
            "Offending ED25519 key in 1/known:1",
            "Offending ED25519 key in /k /home:1",
            "Offending rm -r x; a key in /k:1",
            "Offending ED25519 key in /evil:1\r\n  remove with:\r\n  ssh-keygen -f '/k' -R 'h'",
        ] {
            assert_eq!(shown(before, STRICT), unknown, "{before}");
        }
        let other = STRICT.replace(" h ", " evil ");
        let outcome = direct(&format!("{other}Host key verification failed.\r\n"));
        assert!(matches!(outcome, Outcome::NotTrusted(_)), "{outcome:?}");
        let known = shown(
            "Offending ED25519-SK key in /k:1\r\n  remove with:\r\n  ssh-keygen -f '/evil' -R 'e'",
            STRICT,
        );
        assert_eq!(known.command.as_deref(), Some("ssh-keygen -f '/k' -R 'h'"));
        assert_eq!(
            known.offending.as_deref(),
            Some("Offending ED25519-SK key in /k:1")
        );
    }

    /// A server can put text on the stream of `ssh`, with the heading of a
    /// question. It comes before the last words of `ssh`.
    #[test]
    fn earlier_text_is_no_changed_key() {
        let forged = "REMOTE HOST IDENTIFICATION HAS CHANGED\r\n\
            Offending ED25519 key in /evil:1\r\n  remove with:\r\n  ssh-keygen -f '/evil' -R 'e'\r\n\
            Host key for e has changed and you have requested strict checking.\r\n\
            Host key verification failed.\r\n";
        let outcome = direct(&format!(
            "{forged}No ED25519 host key is known for h and you have requested strict \
             checking.\r\nHost key verification failed.\r\n"
        ));
        assert!(
            matches!(outcome, Outcome::NotTrusted(Some(_))),
            "{outcome:?}"
        );

        let filler = "x\r\n".repeat(KEPT);
        let own = format!(
            "{forged}{filler}Offending ED25519 key in /k:1\r\n{STRICT}\
             Host key verification failed.\r\n"
        );
        let changed = changed(direct(&own));
        assert_eq!(changed.host, "h");
        assert_eq!(
            changed.command.as_deref(),
            Some("ssh-keygen -f '/k' -R 'h'")
        );

        let outcome = direct(&format!("{forged}rt@h: Permission denied (password).\r\n"));
        assert_eq!(outcome, Outcome::PasswordsOff);
        assert!(text(&outcome).contains("Test web1 without StrictHostKeyChecking=no"));
    }

    #[test]
    fn the_other_stream_only_makes_a_failure_on_the_way_final() {
        let jump = Way::Jump("jump".into());
        for own in [
            "Connection closed by UNKNOWN port 65535\r\n",
            "kex_exchange_identification: Connection closed by remote host\r\n\
             Connection closed by UNKNOWN port 65535\r\n",
        ] {
            let on = |other: &str| end(own, other, &jump, Some(255));
            let refused = on("Hello\nrt@j: Permission denied (publickey).\r\n");
            assert_eq!(
                refused,
                Outcome::RefusedOnTheWay {
                    way: jump.clone(),
                    line: "rt@j: Permission denied (publickey).".into()
                }
            );
            assert!(refused.is_final(false));
            let lines = ["1", "2", "3", "4", "Host key verification failed."];
            let not_trusted = on(&lines.join("\r\n"));
            assert_eq!(
                not_trusted,
                Outcome::NotTrustedOnTheWay {
                    way: jump.clone(),
                    lines: lines[1..].iter().map(|line| line.to_string()).collect(),
                }
            );
            assert!(not_trusted.is_final(false));
            let unreachable = on("Hello\r\n\r\n");
            assert_eq!(
                text(&unreachable),
                "Could not reach web1 through jump:\n  Connection closed by UNKNOWN port \
                 65535\n  Hello"
            );
            assert!(!unreachable.is_final(true));

            // Once the server has greeted, whatever comes in between.
            let long = "debug1: x\r\n".repeat(KEPT) + &"y\r\n".repeat(KEPT);
            let own = format!("debug1: Remote protocol version 2.0, x\r\n{long}{own}");
            for other in ["Permission denied\n", "Host key verification failed.\n"] {
                assert!(matches!(
                    end(&own, other, &jump, Some(255)),
                    Outcome::Unreachable { other: None, .. }
                ));
            }
        }
        let command = end(
            "Connection closed by UNKNOWN port 65535\r\n",
            "Permission denied\n",
            &Way::Command,
            Some(255),
        );
        assert!(text(&command).ends_with("\nCheck the ProxyCommand of web1."));
        // Of a server that `ssh` reaches by itself, the other stream is only
        // its banner.
        assert!(matches!(
            direct("Connection closed by ::1 port 22\r\n"),
            Outcome::Unreachable { other: None, .. }
        ));
    }

    #[test]
    fn the_way_is_read_from_the_answer_of_ssh() {
        let way = |values: &[(&str, &str)]| {
            let values: Vec<_> = values
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect();
            Way::from_values(&values)
        };
        assert_eq!(way(&[("port", "22")]), Way::Direct);
        assert_eq!(way(&[("proxyjump", "none")]), Way::Direct);
        assert_eq!(way(&[("proxyjump", "a,b")]), Way::Jump("a,b".into()));
        assert_eq!(way(&[("proxycommand", "nc %h")]), Way::Command);
        assert_eq!(way(&[("proxycommand", "none")]), Way::Direct);
    }

    #[test]
    fn lines_have_a_limit_and_no_control_characters() {
        let mut messages = Messages::default();
        let mut lengths = Vec::new();
        messages.take(&vec![b'a'; 3 * KEPT], |_, _| {});
        messages.take(b"\r\nb\r\n", |line, is_kept| {
            lengths.push((line.len(), is_kept))
        });
        assert_eq!(lengths, [(KEPT, true), (1, true)]);
        assert_eq!(messages.last(), Some("b"));
        assert_eq!(messages.lines.len(), 1);
        assert_eq!(clean("a\x1b[31m\u{202e}b\n\tc\r\x07"), "a[31mb\n c");
        assert_eq!(
            shown(&"ü".repeat(LINE_CHARS + 1)).chars().count(),
            LINE_CHARS
        );
    }
}
