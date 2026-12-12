//! The Sessions picker and create/rename field use ordinary editor intents.

use super::*;
use crate::{
    editor::shared::SessionRow,
    recovery::{Id, catalog::registry::Cursor},
};

/// A bounded page with stable row selection and complete-click tracking.
#[derive(Clone, Debug, Default)]
pub(crate) struct Dialog {
    pub(crate) rows: Arc<[SessionRow]>,
    pub(crate) highlight: usize,
    pub(crate) revision: u64,
    pub(crate) next: Option<Cursor>,
    pub(crate) previous: Vec<Option<Cursor>>,
    pub(crate) loading: bool,
    current: Option<Cursor>,
    click: Option<(Id, u16, Instant)>,
}

impl AppState {
    pub(super) fn open_sessions(&mut self) -> Option<Intent> {
        self.screen.session.as_ref()?;
        self.opener = self.focus;
        self.focus = Some(Control::SessionList);
        self.modal = Some(Modal::Sessions(Box::new(Dialog {
            loading: true,
            ..Default::default()
        })));
        self.capture = None;
        self.dirty = true;
        Some(Intent::Editor(Action::ListSessions(None)))
    }

    pub(super) fn sessions_reply(&mut self, rows: Arc<[SessionRow]>, next: Option<Cursor>) {
        let Some(Modal::Sessions(dialog)) = &mut self.modal else {
            return;
        };
        if !dialog.loading && dialog.rows == rows && dialog.next == next {
            return;
        }
        let selected = if dialog.loading {
            dialog
                .current
                .is_none()
                .then(|| self.screen.session.as_ref().map(|row| row.id))
                .flatten()
        } else {
            dialog.rows.get(dialog.highlight).map(|row| row.id)
        };
        dialog.highlight = rows
            .iter()
            .position(|row| Some(row.id) == selected)
            .unwrap_or_default();
        dialog.rows = rows;
        dialog.next = next;
        dialog.loading = false;
        dialog.click = None;
        dialog.revision = dialog.revision.wrapping_add(1);
        self.capture = None;
        self.dirty = true;
    }

    pub(super) fn session_click(&mut self, id: Id, line: u16) -> Option<Intent> {
        let Some(Modal::Sessions(dialog)) = &mut self.modal else {
            return None;
        };
        if dialog.loading {
            return None;
        }
        dialog.highlight = dialog.rows.iter().position(|row| row.id == id)?;
        let now = Instant::now();
        let double = dialog.click.is_some_and(|(old, row, at)| {
            old == id && row == line && now.duration_since(at) <= CLICK_INTERVAL
        });
        dialog.click = (!double).then_some((id, line, now));
        self.focus = Some(Control::SessionList);
        self.dirty = true;
        double.then(|| self.select_session(id)).flatten()
    }

    fn select_session(&mut self, id: Id) -> Option<Intent> {
        self.modal = None;
        self.close_search();
        self.revoke_clipboard_target();
        self.tab_change(Action::SelectSession(id))
    }

    pub(super) fn sessions_command(
        &mut self,
        command: Command,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        layout.overlay?;
        if matches!(
            command,
            Command::Tab | Command::FocusNext | Command::FocusPrevious
        ) {
            self.focus = layout.next(self.focus, command == Command::FocusPrevious);
            self.dirty = true;
            return None;
        }
        if let Some(Modal::SessionName { session, text }) = &mut self.modal {
            match command {
                Command::Backspace if self.focus == Some(Control::PathField) => {
                    self.edit_field(FieldEdit::Backspace)
                }
                Command::SelectAll if self.focus == Some(Control::PathField) => {
                    text.clear();
                    self.dirty = true;
                }
                Command::Activate | Command::Newline
                    if matches!(self.focus, Some(Control::PathField | Control::PathSubmit)) =>
                {
                    if let Some(paste) = &mut self.field_paste {
                        paste.submit = true;
                        return None;
                    }
                    let name = text.clone();
                    let action = match session.take() {
                        Some(row) => Action::RenameSession(row.id, row.name, name),
                        None => {
                            self.close_search();
                            self.revoke_clipboard_target();
                            Action::NewSession(name)
                        }
                    };
                    self.modal = None;
                    return self.tab_change(action);
                }
                _ => {}
            }
            return None;
        }
        let Some(Modal::Sessions(dialog)) = &mut self.modal else {
            return None;
        };
        if dialog.loading {
            return None;
        }
        match command {
            Command::Move(movement, _) => {
                let rows = layout.list_rows() as isize;
                let delta = match movement {
                    Movement::Up => -1,
                    Movement::Down => 1,
                    Movement::PageUp => -rows,
                    Movement::PageDown => rows,
                    _ => return None,
                };
                dialog.highlight = dialog
                    .highlight
                    .saturating_add_signed(delta)
                    .min(dialog.rows.len().saturating_sub(1));
                dialog.click = None;
                self.focus = Some(Control::SessionList);
                self.dirty = true;
            }
            Command::Activate | Command::Newline | Command::SelectRow => {
                let row = dialog.rows.get(dialog.highlight).cloned();
                match self.focus? {
                    Control::SessionList | Control::SessionSwitch => {
                        return self.select_session(row?.id);
                    }
                    Control::SessionNew | Control::SessionRename => {
                        let session = if self.focus == Some(Control::SessionRename) {
                            Some(row.filter(|row| !row.default)?)
                        } else {
                            None
                        };
                        let text = session
                            .as_ref()
                            .and_then(|row| row.name.clone())
                            .unwrap_or_default();
                        self.reset_path_field();
                        self.modal = Some(Modal::SessionName { session, text });
                        self.focus = Some(Control::PathField);
                        self.dirty = true;
                    }
                    Control::SessionNext | Control::SessionPrevious => {
                        if self.focus == Some(Control::SessionNext) {
                            let next = dialog.next?;
                            dialog.previous.push(dialog.current);
                            dialog.current = Some(next);
                        } else {
                            dialog.current = dialog.previous.pop()?;
                        }
                        dialog.loading = true;
                        self.focus = Some(Control::SessionList);
                        self.dirty = true;
                        return Some(Intent::Editor(Action::ListSessions(dialog.current)));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        None
    }
}
