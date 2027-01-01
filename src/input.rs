//! Decoded input retains key identity until the current UI surface dispatches it.

use crate::{command::Command, document::Cancellation, spool::Spool, ssh::secret::Secret};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// Maximum interval between completed clicks in the editor or picker.
pub(crate) const CLICK_INTERVAL: Duration = Duration::from_millis(400);

/// The time in which the terminal can report another quick click after the one
/// before. GNOME can be set to allow a second between two presses, and the
/// release comes a while after its press.
pub(crate) const QUICK_CLICK: Duration = Duration::from_secs(2);

/// Owned application input. Paste payloads are private disk files, never giant strings.
#[derive(Clone, Debug)]
pub(crate) enum Input {
    Key(KeyEvent),
    Command(Command),
    Text(String),
    Pointer(MouseEvent),
    /// A press that the terminal counted as one more quick click and left out.
    /// It is known from its release, or from a move with the button down, so
    /// later than it happened. The time is when it probably did.
    MissedPress(MouseEvent, Instant),
    Paste(Arc<Spool>),
    PasteStarted(Cancellation),
    /// A paste into a question of `ssh`, which never was in a file.
    Secret(Arc<Secret>),
    /// A key or a paste for the question of `ssh` with this number (see
    /// [`Vault::question`](crate::ssh::secret::Vault::question)). When that has closed,
    /// it is for nothing else.
    ForQuestion(u64, Answering),
    Notice(String),
    PasteRejected(String),
    KeyboardSupported,
    FocusLost,
    FocusGained,
    Resize(u16, u16),
}

/// What the user answers a question of `ssh` with.
#[derive(Clone, Debug)]
pub(crate) enum Answering {
    Key(KeyEvent),
    /// See [`Input::Secret`].
    Paste(Arc<Secret>),
    /// A paste that can be no answer, with the reason.
    Rejected(String),
}

impl From<Answering> for Input {
    fn from(answering: Answering) -> Self {
        match answering {
            Answering::Key(key) => Self::Key(key),
            Answering::Paste(secret) => Self::Secret(secret),
            Answering::Rejected(reason) => Self::PasteRejected(reason),
        }
    }
}

/// Unbound printable presses and repeats fall through to ordinary text input.
pub(crate) fn text(key: KeyEvent) -> Option<char> {
    if key.kind != KeyEventKind::Release
        && (key.modifiers - KeyModifiers::SHIFT).is_empty()
        && let KeyCode::Char(ch) = key.code
        && !ch.is_control()
    {
        Some(ch)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEventState;

    fn key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> KeyEvent {
        KeyEvent {
            code,
            modifiers,
            kind,
            state: KeyEventState::NONE,
        }
    }

    /// Only a pressed or repeated printable character with no modifier
    /// other than Shift types text.
    #[test]
    fn only_printable_presses_type_text() {
        use KeyEventKind::{Press, Release, Repeat};
        let none = KeyModifiers::NONE;
        assert_eq!(text(key(KeyCode::Char('a'), none, Press)), Some('a'));
        assert_eq!(text(key(KeyCode::Char('a'), none, Repeat)), Some('a'));
        assert_eq!(
            text(key(KeyCode::Char('A'), KeyModifiers::SHIFT, Press)),
            Some('A')
        );
        assert_eq!(text(key(KeyCode::Char('界'), none, Press)), Some('界'));
        assert_eq!(text(key(KeyCode::Char('a'), none, Release)), None);
        for modifiers in [
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
            KeyModifiers::SUPER,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ] {
            assert_eq!(text(key(KeyCode::Char('a'), modifiers, Press)), None);
        }
        for ch in ['\u{7}', '\u{1b}', '\t', '\u{7f}'] {
            assert_eq!(text(key(KeyCode::Char(ch), none, Press)), None, "{ch:?}");
        }
        assert_eq!(text(key(KeyCode::Enter, none, Press)), None);
        assert_eq!(text(key(KeyCode::F(2), none, Press)), None);
    }
}
