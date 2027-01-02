//! The questions about edits that ede keeps over a quit: **Keep Edits** at Quit,
//! whether to discard them with their tab, and what a save of them does to a file
//! that has changed on its server meanwhile.

use super::{AppState, Control, Intent, LayoutSnapshot, Modal, picker};
use crate::{
    command::{Command, Movement},
    document::Warning,
    editor::{Action, After, NamedConflict, ShortWarning, TabId, warning_lines},
    status::{Severity, StatusMessage},
};

/// The question whether to discard the kept edits of a tab that is to close.
#[derive(Clone, Debug)]
pub(crate) struct Dialog {
    pub(crate) after: After,
    pub(crate) tab: TabId,
    /// What came of the last copy.
    note: Option<String>,
    /// A copy is being written. Until it is there, nobody can discard the text.
    copying: bool,
}

impl AppState {
    /// Whether the question at Quit offers to keep the edits: their server is
    /// not connected, so they can not be saved. ede keeps the text of a tab
    /// without a file anyway.
    pub(crate) fn may_keep(&self, after: After) -> bool {
        let tab = after.target().or(self.screen.tab);
        self.could_keep(after) && self.unconnected_server(tab).is_some()
    }

    /// Whether the question offers that as soon as the connection is gone.
    pub(crate) fn could_keep(&self, after: After) -> bool {
        let tab = after.target().or(self.screen.tab);
        after.quits()
            && self.stream_confirmation.is_none()
            && self.tab_server(tab).is_some()
            && !self.is_untitled(tab)
    }

    /// Where the focus of a question about unsaved changes is first.
    pub(super) fn first_answer(&self, after: After) -> Control {
        if self.may_keep(after) && !self.question_buttons(after).from_cancel {
            Control::KeepEdits
        } else {
            Control::ConfirmCancel
        }
    }

    /// The edits could not be kept, so the question stays.
    pub(super) fn show_not_kept(&mut self, after: After, reason: String) {
        self.guard_busy = false;
        self.unsaved = self.unsaved_next.take();
        self.keep_failed = Some(reason);
        self.guard_after = Some(after);
        self.help = false;
        self.modal = Some(Modal::Confirm(after, None));
        self.focus = Some(self.first_answer(after));
        self.capture = None;
        self.dirty = true;
    }

    /// Whether the text that a close asks about is one without a file in a session
    /// that nobody has connected. It can not be saved on the server then, but it is
    /// on this computer, as kept edits are.
    pub(super) fn is_kept_untitled(&self, after: After) -> bool {
        let tab = after.target().or(self.screen.tab);
        matches!(after, After::Close(_)) && self.waits() && self.is_untitled(tab)
    }

    /// Ask before kept edits go with their tab.
    pub(super) fn ask_about_kept(&mut self, after: After) {
        let Some(tab) = after.target().or(self.screen.tab) else {
            return;
        };
        self.guard_after = Some(after);
        self.help = false;
        self.kept_question = None;
        self.show_kept_question(Dialog {
            after,
            tab,
            note: None,
            copying: false,
        });
    }

    fn show_kept_question(&mut self, dialog: Dialog) {
        self.guard_busy = false;
        self.discarding = false;
        self.modal = Some(Modal::DiscardKept(Box::new(dialog)));
        self.focus = Some(Control::ConfirmCancel);
        self.capture = None;
        self.dirty = true;
    }

    /// Go back from the choice of a file to the question that it is for.
    pub(super) fn back_to_kept_question(&mut self) -> bool {
        let is_open = matches!(self.modal, Some(Modal::Open(_)));
        let Some(dialog) = self.kept_question.take_if(|_| is_open) else {
            return false;
        };
        self.path_tab = None;
        self.show_kept_question(*dialog);
        true
    }

    /// The user has chosen where the copy of the kept edits goes. Nothing when
    /// the file is for another copy.
    pub(super) fn copy_kept_to(&mut self, path: &std::path::Path) -> Option<Intent> {
        let mut dialog = self.kept_question.take()?;
        self.path_tab = None;
        dialog.copying = true;
        dialog.note = None;
        let tab = dialog.tab;
        self.show_kept_question(*dialog);
        let copy = Action::SaveKeptCopy(tab, path.to_owned());
        Some(Intent::Editor(copy))
    }

    /// The copy is there, or not.
    pub(super) fn kept_copied(&mut self, tab: TabId, text: String) {
        self.dirty = true;
        let dialog = match &mut self.modal {
            Some(Modal::DiscardKept(dialog)) => Some(dialog),
            _ => self.kept_question.as_mut(),
        };
        match dialog.filter(|dialog| dialog.tab == tab && dialog.copying) {
            Some(dialog) => {
                dialog.copying = false;
                dialog.note = Some(text);
            }
            None => self.export_feedback = Some(StatusMessage::new(Severity::Info, &text)),
        }
    }

    pub(super) fn kept_command(
        &mut self,
        command: Command,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        if layout.overlay.is_none() || self.guard_busy {
            return None;
        }
        match command {
            Command::Tab | Command::FocusNext | Command::FocusPrevious | Command::Move(..) => {
                let is_back = matches!(
                    command,
                    Command::FocusPrevious | Command::Move(Movement::Left | Movement::Up, _)
                );
                self.focus = layout.next(self.focus, is_back);
                self.dirty = true;
                None
            }
            Command::Activate | Command::Newline => {
                let Some(Modal::DiscardKept(dialog)) = &self.modal else {
                    return None;
                };
                let (after, tab, copying) = (dialog.after, dialog.tab, dialog.copying);
                match self.focus {
                    Some(Control::SaveKeptCopy | Control::ConfirmDiscard) if copying => None,
                    Some(Control::SaveKeptCopy) => {
                        let Some(Modal::DiscardKept(dialog)) = self.modal.take() else {
                            return None;
                        };
                        let intent = self.open_picker(picker::Mode::Copy, Some(tab), None);
                        self.kept_question = Some(dialog);
                        intent
                    }
                    Some(Control::ConfirmDiscard) => {
                        self.guard_busy = true;
                        self.discarding = true;
                        self.dirty = true;
                        Some(Intent::Editor(if self.is_untitled(Some(tab)) {
                            Action::Discard(after, None)
                        } else {
                            Action::DiscardKept(after)
                        }))
                    }
                    _ => self.command(Command::Cancel, layout),
                }
            }
            _ => None,
        }
    }

    /// Whether the question offers to write the text to a file of this computer.
    pub(crate) fn may_copy_kept(&self, dialog: &Dialog) -> bool {
        self.tab_server(Some(dialog.tab)).is_some()
    }

    /// What the question about kept edits says.
    pub(crate) fn kept_question_text(&self, dialog: &Dialog) -> Vec<String> {
        let server = self.tab_server(Some(dialog.tab));
        let what = match server {
            Some(server) if self.is_untitled(Some(dialog.tab)) => {
                let server = &server.name;
                format!("{server} is not connected, so this text cannot be saved there.")
            }
            Some(server) => format!("This Tab has kept edits that are not on {}.", server.name),
            None => "This Tab has kept edits that are not saved.".into(),
        };
        let name = self.tab_label(Some(dialog.tab));
        let mut lines = vec![
            match &self.tab_close {
                Some(batch) if batch.total > 1 => {
                    format!("Close {} of {} — {name}", batch.position, batch.total)
                }
                _ => format!("Close — {name}"),
            },
            format!(
                "{what} Discard {}?",
                if self.is_untitled(Some(dialog.tab)) {
                    "it"
                } else {
                    "them"
                }
            ),
        ];
        if dialog.copying {
            lines.push("Saving the copy…".into());
        }
        lines.extend(dialog.note.clone());
        lines
    }

    /// The question of a save that found another file than the one that the edits
    /// were made to.
    pub(super) fn changed_meanwhile(&self, conflict: NamedConflict, warning: &Warning) -> Modal {
        let tab = Some(conflict.tab);
        let server = self.tab_server(tab);
        let server = server.map_or("the server", |server| &server.name);
        let lines = warning_lines(warning, self.tab_label(tab), server);
        let short = ShortWarning::new(warning, self.tab_label(tab), server);
        let text = self.seen_from_here(conflict.tab, &lines.join("\n"));
        Modal::SaveConflict(conflict, text, short)
    }
}
