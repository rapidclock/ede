//! How a login ended, told from the messages of `ssh`.
//!
//! `ssh` has no better way to say it: its exit status is 255 for nearly
//! everything. What a server or another program wrote must never decide, so
//! ede keeps two streams of messages apart. `ssh`'s own arrive through a pipe
//! of their own, and only their **last** line decides. The other stream has
//! everything else: the text a server shows before the login, what a jump
//! host's `ssh` says, what a proxy command prints. It is used for one thing
//! only: whether a failure on the way to the server is final.

use super::{
    command::quoted,
    probe::{self, Refusal},
};
use crate::text::is_bidi_format;
use std::collections::VecDeque;

/// How much is kept of each stream. It is also the longest line.
const KEPT: usize = 8 * 1024;
/// How many lines of the other stream are shown.
const SHOWN: usize = 4;
/// How many characters of a line are shown above a question.
const LINE_CHARS: usize = 256;

/// The start of the line that shows that the server, or what stands in its
/// place, has greeted `ssh`.
const GREETED: &str = "debug1: Remote protocol version ";
/// Notes about progress at the level that ede sets. They are left out.
const ASIDE: [&str; 6] = [
    "debug1: ",
    "debug2: ",
    "debug3: ",
    "Authenticated to ",
    "Transferred: sent ",
    "Bytes per second: sent ",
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
const UNREACHABLE: [&str; 11] = [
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
/// direction of text. Line breaks stay.
pub(crate) fn clean(text: &str) -> String {
    text.chars()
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
}

/// What is noted of a whole login when its line arrives, so that no later text
/// can push it out.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Notes {
    /// The server has greeted `ssh`.
    pub answered: bool,
    /// The server's key was not known before this login.
    pub accepted: bool,
    /// `ssh` did not look at the server's key.
    pub unchecked: bool,
    /// The server's key is another one than `ssh` has saved.
    pub key_changed: bool,
}

impl Notes {
    /// Look at a line of `ssh`'s own stream.
    pub(super) fn read(&mut self, line: &str) {
        self.answered |= line.starts_with(GREETED);
        self.accepted |= ACCEPTED.iter().any(|start| line.starts_with(start));
        self.unchecked |= line.starts_with(UNCHECKED);
        self.key_changed |= line.contains(KEY_CHANGED);
    }
}

/// A line to show above the next question.
pub(super) fn shown(line: &str) -> String {
    clean(line).chars().take(LINE_CHARS).collect()
}

/// Whether a line after the login says why the connection ended.
pub(super) fn is_reason_of_drop(line: &str) -> bool {
    has_sign(line, &UNREACHABLE)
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
    /// `ssh` asked something, and nobody was there to answer.
    NeedsUser,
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
    pub status: Option<i32>,
}

impl End<'_> {
    pub(super) fn outcome(&self) -> Outcome {
        let Some(last) = self.own.last() else {
            // A fault in the command line is written before the own stream is
            // open. ede writes that line, so this is a fault of ede.
            let last = self.other.last().map(clean);
            return Outcome::Other(last.ok_or(self.status));
        };
        if last.contains(NOT_TRUSTED) {
            let before = self.own.before_last(1);
            return match before.and_then(changed_host) {
                Some(host) => Outcome::ChangedKey(self.changed_key(host)),
                None => Outcome::NotTrusted(before.map(clean)),
            };
        }
        if has_sign(last, &REFUSED) {
            return if self.notes.key_changed {
                Outcome::PasswordsOff
            } else {
                Outcome::Refused(clean(last))
            };
        }
        if last.contains("terminating,") {
            return Outcome::BadOptions(self.own.before_last(1).map(clean));
        }
        if last.contains("subsystem request failed") {
            return Outcome::NoFileTransfer;
        }
        if has_sign(last, &UNREACHABLE) {
            return self.unreachable(last);
        }
        Outcome::Other(Ok(clean(last)))
    }

    fn unreachable(&self, last: &str) -> Outcome {
        let is_on_the_way = !self.notes.answered && last.contains(ON_THE_WAY);
        let other = self.other.last().filter(|_| is_on_the_way);
        let way = if is_on_the_way {
            self.way.clone()
        } else {
            Way::Direct
        };
        match other {
            Some(line) if has_sign(line, &REFUSED) => Outcome::RefusedOnTheWay {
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

    /// Read the fixed run of lines that `ssh` ends with. Text of a server can
    /// come before them and never between them.
    fn changed_key(&self, host: &str) -> ChangedKey {
        let line = |count: usize| self.own.before_last(count).unwrap_or_default().trim();
        let (offending, command) = if line(2).starts_with(OFFENDING) {
            let file = line(2)
                .split_once(" key in ")
                .and_then(|(_, place)| place.rsplit_once(':'))
                .filter(|(_, number)| number.bytes().all(|byte| byte.is_ascii_digit()));
            let command = file.map(|(file, _)| {
                format!("ssh-keygen -f {} -R {}", quoted(file), quoted(host))
            });
            (Some(line(2)), command)
        } else if line(4).starts_with(OFFENDING)
            && line(3) == "remove with:"
            && line(2).starts_with("ssh-keygen -f ")
        {
            (Some(line(4)), Some(line(2).to_owned()))
        } else {
            (None, None)
        };
        ChangedKey {
            host: clean(host),
            command: command.as_deref().map(clean),
            offending: offending.map(clean),
        }
    }
}

/// The server in the line that says that its key has changed.
fn changed_host(line: &str) -> Option<&str> {
    line.strip_prefix(STRICT_START)?.strip_suffix(STRICT_END)
}

impl Outcome {
    /// Whether ede must not try again by itself.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "Stage 08 of 0.5.0 tries again by itself")
    )]
    pub(crate) fn is_final(&self, by_user: bool) -> bool {
        match self {
            Self::Unreachable { .. } => false,
            Self::Other(_) => by_user,
            _ => true,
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
            Self::NeedsUser => one(format!("{name} asks a question. Log in again to answer it.")),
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
            Self::Unreachable { way, reason, other } => {
                let through = match way {
                    Way::Direct => String::new(),
                    Way::Jump(jump) => format!(" through {}", clean(jump)),
                    Way::Command => " through its ProxyCommand".into(),
                };
                let mut lines = vec![
                    format!("Could not reach {name}{through}:"),
                    quote(reason),
                ];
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
