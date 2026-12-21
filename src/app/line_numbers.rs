//! This window's line-number state and the `toggle_line_numbers` command.
//!
//! The saved setting (`[editor] line_numbers`) is the default. The toggle
//! flips this window at once and then saves the new state through the same
//! writer as Settings → Save. A save that cannot run yet (the initial read, a
//! reload or another save is running) waits; the latest state wins. Only a
//! permanent failure (read-only settings, no valid base, a failed write)
//! leaves the change in this window alone, with a message saying so.

use super::AppState;
use crate::settings::{Update, Values};

/// Message suffix while numbers are on but the document is too narrow for them.
const TOO_NARROW: &str = " · too narrow";

/// Window-only line-number state and the toggle's pending save.
#[derive(Debug, Default)]
pub(crate) struct LineNumbers {
    /// This window's state while it differs from the applied setting, or
    /// while a save of it is waiting or running.
    window: Option<bool>,
    /// A toggle's save is waiting for settings to be free.
    waiting: bool,
    /// The state a running toggle save writes.
    saving: Option<bool>,
    /// The toggle's latest message. Editor updates rewrite the status row,
    /// so it is kept until the next deliberate input.
    notice: Option<String>,
}

/// `Line numbers on` or `Line numbers off`.
fn state(shown: bool) -> &'static str {
    if shown {
        "Line numbers on"
    } else {
        "Line numbers off"
    }
}

impl AppState {
    /// Whether this window shows line numbers (where there is room).
    pub(crate) fn line_numbers_shown(&self) -> bool {
        self.line_numbers
            .window
            .unwrap_or(self.settings.applied.values.line_numbers())
    }

    /// This window's state when it differs from the saved setting, for the
    /// Settings row's `(this window: …)` note.
    pub(crate) fn window_line_numbers(&self) -> Option<bool> {
        self.line_numbers
            .window
            .filter(|shown| *shown != self.settings.applied.values.line_numbers())
    }

    /// `message` with ` · too narrow` when numbers are on but the document
    /// is too narrow to show them.
    fn line_numbers_message(&mut self, message: &str) {
        let lines = self.active_line_count().unwrap_or(1);
        let narrow = self.line_numbers_shown()
            && crate::text::gutter_width(lines, self.document_columns, true) == 0;
        let text = if narrow {
            format!("{message}{TOO_NARROW}")
        } else {
            message.to_owned()
        };
        self.message(&text);
        self.line_numbers.notice = Some(text);
    }

    /// The toggle's message while it still holds the status row.
    pub(crate) fn line_numbers_notice(&self) -> Option<&str> {
        self.line_numbers.notice.as_deref()
    }

    /// Release the status row to ordinary messages.
    pub(crate) fn clear_line_numbers_notice(&mut self) {
        if self.line_numbers.notice.take().is_some() {
            let status = self.screen_status(&self.screen);
            self.notify(status);
        }
    }

    /// `toggle_line_numbers`: flip this window now, then save the new state.
    pub(crate) fn toggle_line_numbers(&mut self) {
        let shown = !self.line_numbers_shown();
        self.line_numbers.window = Some(shown);
        self.dirty = true;
        if self.config_location.user_directory().is_none() {
            self.line_numbers.waiting = false;
            self.line_numbers_message(&format!("{} · not saved (read-only)", state(shown)));
            return;
        }
        self.line_numbers.waiting = true;
        self.line_numbers_message(state(shown));
        self.save_line_numbers();
    }

    /// Start a waiting toggle save once settings are free. Called after each
    /// toggle and from [`AppState::poll_settings`].
    pub(crate) fn save_line_numbers(&mut self) {
        if !self.line_numbers.waiting
            || self.line_numbers.saving.is_some()
            || self.settings.busy()
        {
            return;
        }
        self.line_numbers.waiting = false;
        let Some(shown) = self.line_numbers.window else {
            return;
        };
        let applied = self.settings.applied.values;
        if shown == applied.line_numbers() {
            // The file already holds this state: nothing to write.
            self.line_numbers.window = None;
            self.line_numbers_message(&format!("{} (saved)", state(shown)));
            return;
        }
        let result = match self.settings.base.clone() {
            Some(base) => {
                let mut revision = self.settings.applied.clone();
                revision.values.line_numbers = (!shown).then_some(false);
                self.settings.save(&self.config_location, base, revision)
            }
            None => Err("Reload a valid settings file before saving".into()),
        };
        match result {
            Ok(()) => self.line_numbers.saving = Some(shown),
            Err(error) => {
                if self.settings.diagnostic.is_none() {
                    self.settings.diagnostic = Some(error);
                }
                self.line_numbers_message(&format!("{} · unsaved (see Settings)", state(shown)));
            }
        }
    }

    /// Reconcile this window's state with a settings update. `before` is the
    /// applied values before the update.
    pub(crate) fn line_numbers_settled(&mut self, update: Update, before: Values) {
        let after = self.settings.applied.values.line_numbers();
        if let Some(shown) = self.line_numbers.saving.take() {
            if update == Update::WriteApplied {
                if self.line_numbers.window == Some(after) {
                    self.line_numbers.window = None;
                }
                if !self.line_numbers.waiting {
                    self.line_numbers_message(&format!("{} (saved)", state(shown)));
                }
            } else {
                // A failed or cancelled save is permanent: stop trying.
                self.line_numbers.waiting = false;
                let shown = self.line_numbers_shown();
                self.line_numbers_message(&format!("{} · unsaved (see Settings)", state(shown)));
            }
        } else if !self.line_numbers.waiting
            && matches!(update, Update::ReadApplied | Update::WriteApplied)
            && before.line_numbers() != after
        {
            // Settings → Save or Reload applied a different value.
            self.line_numbers.window = None;
        }
        if self.line_numbers.window == Some(after) && !self.line_numbers.waiting {
            self.line_numbers.window = None;
        }
        self.dirty = true;
    }
}
