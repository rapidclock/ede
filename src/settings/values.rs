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
}

impl Scalar {
    pub const ALL: [Self; 7] = [
        Self::Checkpoint,
        Self::Document,
        Self::Line,
        Self::Timeout,
        Self::FindMatchRows,
        Self::RemoteCopyLimit,
        Self::TmuxTimeout,
    ];

    pub const fn table(self) -> &'static str {
        match self {
            Self::Checkpoint => "recovery",
            Self::FindMatchRows => "editor",
            Self::RemoteCopyLimit | Self::TmuxTimeout => "clipboard",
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
        }
    }

    pub const fn maximum(self) -> u64 {
        match self {
            Self::Checkpoint => 3600,
            Self::FindMatchRows => 10,
            Self::RemoteCopyLimit | Self::TmuxTimeout => i64::MAX as u64,
            _ => self.default(),
        }
    }

    /// Report a qualified diagnostic and reuse the same range for UI and TOML.
    pub fn validate(self, value: Option<u64>) -> Result<u64, String> {
        value
            .filter(|value| (1..=self.maximum()).contains(value))
            .ok_or_else(|| {
                format!(
                    "{}.{}: expected an integer from 1 to {}",
                    self.table(),
                    self.id(),
                    self.maximum()
                )
            })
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
