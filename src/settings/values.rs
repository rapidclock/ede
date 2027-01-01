//! Validated scalar values shared by persistence, editor runtime, and settings controls.

use crate::document::Newline;
use std::time::{Duration, Instant};

/// Individual configurable scalar fields, in display order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Scalar {
    Checkpoint,
    Document,
    Line,
    Timeout,
    FindMatchRows,
    RemoteCopyLimit,
    TmuxTimeout,
    MaxRedirects,
    PollDelay,
    /// Seconds without a sign of life after which an ssh connection is
    /// dropped.
    DropSilent,
}

impl Scalar {
    pub const ALL: [Self; 10] = [
        Self::Checkpoint,
        Self::Document,
        Self::Line,
        Self::Timeout,
        Self::FindMatchRows,
        Self::RemoteCopyLimit,
        Self::TmuxTimeout,
        Self::MaxRedirects,
        Self::PollDelay,
        Self::DropSilent,
    ];

    /// Dotted TOML table path holding the key, such as `remote.http.redirects`.
    pub const fn table(self) -> &'static str {
        match self {
            Self::Checkpoint => "recovery",
            Self::FindMatchRows => "editor",
            Self::RemoteCopyLimit | Self::TmuxTimeout => "clipboard",
            Self::MaxRedirects => REDIRECTS,
            Self::PollDelay => POLLING,
            Self::DropSilent => "ssh",
            _ => "highlighting",
        }
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::Checkpoint => "checkpoint_interval_seconds",
            Self::Document => "max_document_bytes",
            Self::Line => "max_line_bytes",
            Self::Timeout => "parse_timeout_ms",
            Self::FindMatchRows => "find_match_rows",
            Self::RemoteCopyLimit => "remote_copy_limit",
            Self::TmuxTimeout => "tmux_timeout",
            Self::MaxRedirects => "max",
            Self::PollDelay => "delay_seconds",
            Self::DropSilent => "drop_silent_after_seconds",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Checkpoint => "Checkpoint interval (s)",
            Self::Document => "Document limit (B)",
            Self::Line => "Line limit (bytes)",
            Self::Timeout => "Parse timeout (ms)",
            Self::FindMatchRows => "Find match rows",
            Self::RemoteCopyLimit => "Remote copy limit",
            Self::TmuxTimeout => "tmux clipboard timeout",
            Self::MaxRedirects => "Max redirects",
            Self::PollDelay => "Poll delay (s)",
            Self::DropSilent => "Drop a silent connection after (s)",
        }
    }

    pub const fn default(self) -> u64 {
        match self {
            Self::Checkpoint => 5,
            Self::Document => 20 * 1024 * 1024,
            Self::Line => 64 * 1024,
            Self::Timeout => 250,
            Self::FindMatchRows => 3,
            Self::RemoteCopyLimit => 10,
            Self::TmuxTimeout => 2,
            Self::MaxRedirects => 5,
            Self::PollDelay => 60,
            Self::DropSilent => 45,
        }
    }

    /// Smallest accepted value.
    pub const fn minimum(self) -> u64 {
        match self {
            Self::PollDelay => 10,
            Self::DropSilent => 5,
            _ => 1,
        }
    }

    pub const fn maximum(self) -> u64 {
        match self {
            Self::Checkpoint | Self::DropSilent => 3600,
            Self::FindMatchRows => 10,
            Self::RemoteCopyLimit | Self::TmuxTimeout => i64::MAX as u64,
            Self::MaxRedirects => crate::remote::MAX_REDIRECTS,
            Self::PollDelay => 10_000,
            _ => self.default(),
        }
    }

    /// Report a qualified diagnostic and reuse the same range for UI and TOML.
    pub fn validate(self, value: Option<u64>) -> Result<u64, String> {
        value
            .filter(|value| (self.minimum()..=self.maximum()).contains(value))
            .ok_or_else(|| {
                format!(
                    "{}.{}: expected an integer from {} to {}",
                    self.table(),
                    self.id(),
                    self.minimum(),
                    self.maximum()
                )
            })
    }
}

/// `[remote]`: the master switch for opening remote files.
pub(crate) const REMOTE: &str = "remote";
/// `[remote.polling]`: the polling master switch and delay.
pub(crate) const POLLING: &str = "remote.polling";
/// `[remote.http]`: protocols and allowed domains.
pub(crate) const HTTP: &str = "remote.http";
/// `[remote.http.redirects]`: redirect rules.
pub(crate) const REDIRECTS: &str = "remote.http.redirects";
/// `[remote.http.ssl]`: Skip SSL Verification and its domain list.
pub(crate) const SSL: &str = "remote.http.ssl";

/// On/off settings of the Remote section, in display order.
///
/// HTTP and HTTPS are stored together as the `remote.http.protocols` array;
/// every other flag is a boolean key named by [`Flag::key`]. Files written by
/// 0.2.4 kept the redirect flags directly in `[remote]` under
/// [`Flag::legacy_id`]; those still load.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Flag {
    RemoteEnabled,
    Http,
    Https,
    FollowRedirects,
    LeaveDomains,
    HttpsToHttp,
    PollEnabled,
    SkipVerification,
}

impl Flag {
    pub const ALL: [Self; 8] = [
        Self::RemoteEnabled,
        Self::Http,
        Self::Https,
        Self::FollowRedirects,
        Self::LeaveDomains,
        Self::HttpsToHttp,
        Self::PollEnabled,
        Self::SkipVerification,
    ];

    /// The dotted table and boolean key, or `None` for the two protocol flags.
    pub const fn key(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::RemoteEnabled => Some((REMOTE, "enabled")),
            Self::FollowRedirects => Some((REDIRECTS, "follow")),
            Self::LeaveDomains => Some((REDIRECTS, "leave_allowed_domains")),
            Self::HttpsToHttp => Some((REDIRECTS, "https_to_http")),
            Self::PollEnabled => Some((POLLING, "enabled")),
            Self::SkipVerification => Some((SSL, "skip_verification")),
            Self::Http | Self::Https => None,
        }
    }

    /// The 0.2.4 key directly in `[remote]`, for flags that moved.
    pub const fn legacy_id(self) -> Option<&'static str> {
        match self {
            Self::FollowRedirects => Some("follow_redirects"),
            Self::LeaveDomains => Some("redirects_leave_allowed_domains"),
            Self::HttpsToHttp => Some("redirects_https_to_http"),
            _ => None,
        }
    }

    /// Row label in Settings.
    pub const fn label(self) -> &'static str {
        match self {
            Self::RemoteEnabled => "Open HTTP(S) addresses",
            Self::Http => "HTTP",
            Self::Https => "HTTPS",
            Self::FollowRedirects => "Follow redirects",
            Self::LeaveDomains => "Redirects may leave allowed domains",
            Self::HttpsToHttp => "Allow HTTPS-to-HTTP redirects",
            Self::PollEnabled => "Poll remote tabs",
            Self::SkipVerification => "Skip SSL Verification",
        }
    }

    /// Effective value when the file does not set it. Secure by default.
    pub const fn default(self) -> bool {
        matches!(self, Self::Http | Self::Https | Self::FollowRedirects)
    }
}

/// Units displayed in Settings and stored alongside the entered number.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ClipboardUnit {
    Kb,
    Mb,
    Gb,
    Millisecond,
    Second,
}

impl ClipboardUnit {
    pub const SIZE: [Self; 3] = [Self::Kb, Self::Mb, Self::Gb];
    pub const TIME: [Self; 2] = [Self::Millisecond, Self::Second];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Kb => "KB",
            Self::Mb => "MB",
            Self::Gb => "GB",
            Self::Millisecond => "ms",
            Self::Second => "s",
        }
    }

    const fn multiplier(self) -> u64 {
        match self {
            Self::Kb | Self::Second => 1_000,
            Self::Mb => 1_000_000,
            Self::Gb => 1_000_000_000,
            Self::Millisecond => 1,
        }
    }
}

/// An explicit policy for access to external clipboards.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ClipboardMode {
    Internal,
    #[default]
    Automatic,
}

impl ClipboardMode {
    /// Stable configuration value.
    pub fn id(self) -> &'static str {
        match self {
            Self::Internal => "internal",
            Self::Automatic => "both",
        }
    }

    /// Read a stable configuration value.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "internal" => Some(Self::Internal),
            "system" | "both" => Some(Self::Automatic),
            _ => None,
        }
    }
}

/// How the line-number gutter numbers its rows.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum LineNumberStyle {
    /// Every row shows its own line number.
    #[default]
    Absolute,
    /// The caret's row shows its own line number; every other row shows its
    /// distance from the caret's line.
    Relative,
}

impl LineNumberStyle {
    /// Both styles, in Settings order.
    pub const ALL: [Self; 2] = [Self::Absolute, Self::Relative];

    /// Stable `config.toml` value.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Absolute => "absolute",
            Self::Relative => "relative",
        }
    }

    /// Settings label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Absolute => "Absolute",
            Self::Relative => "Relative",
        }
    }

    /// Read a configuration value, ignoring ASCII case.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|style| value.eq_ignore_ascii_case(style.id()))
    }

    /// The other style.
    pub const fn other(self) -> Self {
        match self {
            Self::Absolute => Self::Relative,
            Self::Relative => Self::Absolute,
        }
    }
}

/// Which modified left click on document text adds a caret.
///
/// Terminals differ in which modifiers they pass to an application, so the
/// click is a choice: plain Ctrl+click is kept by xterm for its own menus,
/// and iTerm2 uses Option (Alt) to bypass mouse reporting. A click that is
/// not chosen keeps its ordinary meaning, except that Alt+click stops
/// extending the selection while [`Self::Alt`] is chosen.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum AddCaretClick {
    /// Ctrl+click.
    #[default]
    Ctrl,
    /// Ctrl+Alt+click.
    CtrlAlt,
    /// Alt+click.
    Alt,
    /// No click adds a caret.
    Off,
}

impl AddCaretClick {
    /// Every choice, in Settings order.
    pub const ALL: [Self; 4] = [Self::Ctrl, Self::CtrlAlt, Self::Alt, Self::Off];

    /// Stable `config.toml` value.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Ctrl => "ctrl",
            Self::CtrlAlt => "ctrl+alt",
            Self::Alt => "alt",
            Self::Off => "off",
        }
    }

    /// Settings label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ctrl => "Ctrl",
            Self::CtrlAlt => "Ctrl+Alt",
            Self::Alt => "Alt",
            Self::Off => "Off",
        }
    }

    /// Read a configuration value, ignoring ASCII case.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|click| value.eq_ignore_ascii_case(click.id()))
    }

    /// The next choice in Settings order, wrapping to the first.
    pub fn next(self) -> Self {
        let index = Self::ALL
            .iter()
            .position(|click| *click == self)
            .unwrap_or(0);
        Self::ALL[(index + 1) % Self::ALL.len()]
    }
}

/// Explicit overrides are separate from their effective defaults.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Values {
    scalars: [Option<u64>; Scalar::ALL.len()],
    pub(crate) clipboard_override: Option<ClipboardMode>,
    pub(crate) remote_copy_unit: Option<ClipboardUnit>,
    pub(crate) tmux_timeout_unit: Option<ClipboardUnit>,
    pub(crate) tmux_copy_all: Option<bool>,
    /// Fallback for documents with no LF or CRLF yet.
    pub(crate) default_line_ending: Option<Newline>,
    /// `[editor] line_numbers`; unset means on.
    pub(crate) line_numbers: Option<bool>,
    /// `[editor] line_number_style`; unset means Absolute.
    pub(crate) line_number_style: Option<LineNumberStyle>,
    /// `[editor] add_caret_click`; unset means Ctrl.
    pub(crate) add_caret_click: Option<AddCaretClick>,
    /// `[editor] occurrence_hints`; unset means on.
    pub(crate) occurrence_hints: Option<bool>,
    flags: [Option<bool>; Flag::ALL.len()],
}

impl Values {
    pub fn set(&mut self, setting: Scalar, value: Option<u64>) {
        self.scalars[setting as usize] = value;
    }

    pub fn override_value(self, setting: Scalar) -> Option<u64> {
        self.scalars[setting as usize]
    }

    pub fn get(self, setting: Scalar) -> u64 {
        self.override_value(setting)
            .unwrap_or_else(|| setting.default())
    }

    pub fn set_flag(&mut self, flag: Flag, value: Option<bool>) {
        self.flags[flag as usize] = value;
    }

    pub fn flag_override(self, flag: Flag) -> Option<bool> {
        self.flags[flag as usize]
    }

    pub fn flag(self, flag: Flag) -> bool {
        self.flag_override(flag).unwrap_or(flag.default())
    }

    /// Delay between the end of one remote check and the start of the next.
    pub fn poll_delay(self) -> Duration {
        Duration::from_secs(self.get(Scalar::PollDelay))
    }

    pub fn checkpoint(self) -> Duration {
        Duration::from_secs(self.get(Scalar::Checkpoint))
    }

    /// Effective normal-session destination.
    pub fn clipboard_mode(self) -> ClipboardMode {
        self.clipboard_override.unwrap_or_default()
    }

    pub fn copy_unit(self) -> ClipboardUnit {
        self.remote_copy_unit.unwrap_or(ClipboardUnit::Mb)
    }

    pub fn timeout_unit(self) -> ClipboardUnit {
        self.tmux_timeout_unit.unwrap_or(ClipboardUnit::Second)
    }

    pub fn copy_limit(self) -> u64 {
        self.get(Scalar::RemoteCopyLimit) * self.copy_unit().multiplier()
    }

    pub fn tmux_timeout(self) -> Duration {
        Duration::from_millis(self.get(Scalar::TmuxTimeout) * self.timeout_unit().multiplier())
    }

    /// Check paired fields before accepting a Settings draft or configuration file.
    pub fn validate_clipboard(self) -> Result<(), String> {
        if self
            .get(Scalar::RemoteCopyLimit)
            .checked_mul(self.copy_unit().multiplier())
            .is_none()
        {
            return Err("clipboard.remote_copy_limit: size too large for the selected unit".into());
        }
        if self
            .get(Scalar::TmuxTimeout)
            .checked_mul(self.timeout_unit().multiplier())
            .and_then(|ms| Instant::now().checked_add(Duration::from_millis(ms)))
            .is_none()
        {
            return Err("clipboard.tmux_timeout: duration too large for the selected unit".into());
        }
        Ok(())
    }

    /// Whether the line-number gutter is shown (on unless turned off).
    pub fn line_numbers(self) -> bool {
        self.line_numbers.unwrap_or(true)
    }

    /// Effective numbering style of the gutter.
    pub fn line_number_style(self) -> LineNumberStyle {
        self.line_number_style.unwrap_or_default()
    }

    /// The modified click that adds a caret.
    pub fn add_caret_click(self) -> AddCaretClick {
        self.add_caret_click.unwrap_or_default()
    }

    /// Whether other occurrences of a selected word are underlined (on
    /// unless turned off).
    pub fn occurrence_hints(self) -> bool {
        self.occurrence_hints.unwrap_or(true)
    }

    /// Effective line ending for documents with no detected style.
    pub fn default_line_ending(self) -> Newline {
        self.default_line_ending.unwrap_or_default()
    }

    pub fn syntax(self) -> SyntaxLimits {
        SyntaxLimits {
            document: self.get(Scalar::Document),
            line: self.get(Scalar::Line) as usize,
            timeout: Duration::from_millis(self.get(Scalar::Timeout)),
        }
    }
}

/// Analysis limits can be tightened inside the fixed syntax worker resource envelope.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SyntaxLimits {
    pub document: u64,
    pub line: usize,
    pub timeout: Duration,
}

impl Default for SyntaxLimits {
    fn default() -> Self {
        Values::default().syntax()
    }
}
