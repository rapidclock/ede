//! Modal routing for the file picker and the overflow tab list.

use super::*;
use crate::picker::Browse;

impl AppState {
    /// Open a details dialog without changing the active document or its viewport.
    pub(super) fn open_tab_details(&mut self, tab: Option<TabId>, from_tabs: bool) {
        // A file opened through a link keeps the link's path; show where it
        // leads too, for the active tab or a parked one.
        let path = if tab == self.screen.tab {
            self.screen.path.as_ref()
        } else {
            self.screen
                .tabs
                .iter()
                .find(|summary| Some(summary.id) == tab)
                .and_then(|summary| summary.path.as_ref())
        };
        let resolved = path.and_then(|path| {
            std::fs::canonicalize(path)
                .ok()
                .filter(|real| real != path)
                .map(|real| crate::text::safe(&real.to_string_lossy()))
        });
        self.modal = Some(Modal::TabDetails {
            tab,
            from_tabs,
            resolved,
        });
        self.focus_details();
    }

    /// Open About, carrying the Settings control to restore for legacy bindings.
    pub(super) fn open_about(&mut self, settings_focus: Option<Control>) {
        self.modal = Some(Modal::About { settings_focus });
        self.focus_details();
    }

    /// Let a user read a full diagnostic without leaving the current Settings draft.
    pub(super) fn open_settings_diagnostic(&mut self, text: String, settings_focus: Control) {
        self.modal = Some(Modal::SettingsDiagnostic {
            text,
            settings_focus,
        });
        self.focus_details();
    }

    fn focus_details(&mut self) {
        self.focus = Some(Control::DetailsClose);
        self.help_scroll = 0;
        self.capture = None;
        self.dirty = true;
    }

    /// Restore the parent of a child dialog without consuming the workspace opener.
    pub(super) fn return_to_parent(&mut self) -> bool {
        (self.modal, self.focus) = match &self.modal {
            Some(Modal::TabDetails {
                tab,
                from_tabs: true,
                ..
            }) => (Some(Modal::Tabs(*tab)), Some(Control::TabListDetails)),
            Some(
                Modal::About {
                    settings_focus: Some(focus),
                }
                | Modal::SettingsDiagnostic {
                    settings_focus: focus,
                    ..
                },
            ) => (Some(Modal::Settings), Some(*focus)),
            _ => return false,
        };
        self.capture = None;
        self.dirty = true;
        true
    }

    /// The tab an alert or Tab Details offers to close, while it is open
    /// and marked `!`: the tab an alert names (an alert that names none,
    /// such as a recovery or session error, offers nothing), or the tab
    /// Tab Details describes.
    pub(crate) fn details_close_tab_target(&self) -> Option<TabId> {
        let tab = match self.modal {
            Some(Modal::Details(_, tab)) => tab?,
            Some(Modal::TabDetails { tab, .. }) => tab?,
            _ => return None,
        };
        self.screen
            .tabs
            .iter()
            .any(|entry| entry.id == tab && entry.attention)
            .then_some(tab)
    }

    /// Details can refresh only the named, non-streaming tab they describe.
    pub(crate) fn details_refresh_target(&self) -> Option<TabId> {
        let tab = match self.modal {
            Some(Modal::TabDetails { tab, .. }) => tab?,
            // An alert's own tab, else (as before) the active tab.
            Some(Modal::Details(_, tab)) => tab.or(self.screen.tab)?,
            _ => return None,
        };
        if self.screen.tab == Some(tab) {
            return (self.screen.path.is_some() && self.screen.stream.is_none()).then_some(tab);
        }
        self.screen.tabs.iter().find_map(|entry| {
            (entry.id == tab && entry.path_hint.is_some() && entry.stream.is_none()).then_some(tab)
        })
    }

    /// Live-source status of the tab an open Tab Details dialog describes,
    /// whether it is active or parked.
    pub(crate) fn details_stream(&self) -> Option<&crate::editor::StreamStatus> {
        let Some(Modal::TabDetails { tab: Some(tab), .. }) = self.modal else {
            return None;
        };
        self.stream_status(tab)
    }

    /// Report the status of the tab that the open Details dialog describes.
    pub(crate) fn details_line_ending(&self) -> Option<(TabId, crate::editor::LineEndingStatus)> {
        let Some(Modal::TabDetails { tab: Some(id), .. }) = self.modal else {
            return None;
        };
        self.screen
            .tabs
            .iter()
            .find_map(|tab| (tab.id == id).then_some((id, tab.line_ending)))
    }

    /// Display the running package version and the resolved configuration path safely.
    pub(crate) fn about(&self) -> String {
        let location = self.config_location.display_file().map_or_else(
            || "Configuration path unavailable".into(),
            |path| format!("Configuration file\n{path}"),
        );
        let suffix = if self.config_location.safe() {
            "\nSafe config uses bundled settings."
        } else {
            ""
        };
        format!("ede {}\n{location}{suffix}", env!("CARGO_PKG_VERSION"))
    }

    /// Apply a choice to the tab the picker was opened for, or keep it pending at tiny sizes.
    pub(super) fn syntax_picker_command(
        &mut self,
        command: Command,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        if layout.list_rows() == 0 {
            return None;
        }
        if matches!(command, Command::Activate | Command::Newline)
            && self.focus == Some(Control::PathCancel)
        {
            return self.command(Command::Cancel, layout);
        }
        let (row, end) = match &mut self.modal {
            Some(Modal::Language { row, .. }) => (row, Choice::options().count() - 1),
            Some(Modal::SyntaxTheme { config, row }) => (row, config.themes().count() - 1),
            _ => return None,
        };
        *row = match command {
            Command::FocusNext | Command::FocusPrevious => {
                let backwards = command == Command::FocusPrevious;
                if self.focus == Some(Control::PathCancel) {
                    if backwards { end } else { 0 }
                } else if (backwards && *row == 0) || (!backwards && *row == end) {
                    self.focus = Some(Control::PathCancel);
                    self.dirty = true;
                    return None;
                } else if backwards {
                    *row - 1
                } else {
                    *row + 1
                }
            }
            Command::Move(Movement::Up, _) => row.saturating_sub(1),
            Command::Move(Movement::Down, _) => (*row + 1).min(end),
            Command::Move(Movement::Home | Movement::Start, _) => 0,
            Command::Move(Movement::End | Movement::Finish, _) => end,
            Command::Move(Movement::PageUp, _) => row.saturating_sub(layout.list_rows() as usize),
            Command::Move(Movement::PageDown, _) => (*row + layout.list_rows() as usize).min(end),
            Command::Newline | Command::Activate | Command::SelectRow => {
                let row = match self.focus {
                    Some(Control::LanguageRow(clicked)) if command == Command::Activate => clicked,
                    _ => *row,
                };
                let action = match &self.modal {
                    Some(Modal::Language { tab, .. }) => {
                        Action::SetLanguage(*tab, Choice::options().nth(row)?)
                    }
                    Some(Modal::SyntaxTheme { config, .. }) => {
                        Action::SyntaxTheme(Arc::from(config.themes().nth(row)?))
                    }
                    _ => return None,
                };
                self.modal = None;
                self.focus = self.opener.take().or(Some(Control::Content));
                self.capture = None;
                self.dirty = true;
                return Some(Intent::Editor(action));
            }
            _ => return None,
        };
        self.focus = Some(Control::LanguageRow(*row));
        self.dirty = true;
        None
    }

    pub(super) fn tab_change(&mut self, action: Action) -> Option<Intent> {
        self.capture = None;
        self.opener = None;
        self.focus = Some(Control::Content);
        self.dirty = true;
        Some(Intent::Editor(action))
    }

    pub(super) fn paste_target(&self) -> PasteTarget {
        if self.search_field_focused() {
            return PasteTarget::SearchField(self.field_generation, self.search.field);
        }
        if self.field_open()
            && (matches!(
                self.focus,
                Some(Control::PathField | Control::SettingsField | Control::FolderName)
            ) || self.search_field_focused())
        {
            PasteTarget::Field(self.field_generation)
        } else if self.editor_focused() && self.ready() && self.guard_request.is_none() {
            if self.screen.stream.is_some() {
                PasteTarget::ReadOnly
            } else {
                PasteTarget::Tab(self.screen.tab)
            }
        } else {
            PasteTarget::Ignore
        }
    }

    /// A paste from the list starts editing the displayed path.
    pub(super) fn focus_picker_paste(&mut self, layout: &LayoutSnapshot) -> bool {
        if layout.overlay.is_some()
            && matches!(
                self.focus,
                Some(Control::PathField | Control::PickerList | Control::PickerRow(_))
            )
            && let Some(dialog) = self.revoke_picker()
        {
            dialog.field_target = true;
            self.focus = Some(Control::PathField);
            true
        } else {
            false
        }
    }

    /// Open the shared picker and capture the original destination tab and guard.
    pub(super) fn open_picker(
        &mut self,
        mode: picker::Mode,
        tab: Option<TabId>,
        after: Option<After>,
    ) -> Option<Intent> {
        if self.modal.is_none() && self.guard_request.is_none() {
            self.opener = self.focus;
        }
        let directory = if matches!(mode, picker::Mode::Save | picker::Mode::SaveRemote)
            && let Some(root) = self.folder_save_root()
        {
            // A folder session saves into its folder; the picker can browse anywhere.
            root
        } else if mode.destination() {
            self.launch_directory.clone()
        } else {
            self.screen
                .path
                .as_deref()
                .and_then(std::path::Path::parent)
                .map_or_else(|| self.launch_directory.clone(), std::path::Path::to_owned)
        };
        self.reset_path_field();
        self.conflict_copy = None;
        self.path_tab = tab;
        self.guarded_path = after;
        self.modal = Some(Modal::Open(Box::new(picker::Dialog::new(
            directory.clone(),
            mode,
        ))));
        self.focus = Some(if mode.destination() {
            Control::PathField
        } else {
            Control::PickerList
        });
        self.request_picker(picker::Operation::Browse {
            directory,
            page: Browse::First,
            prefix: None,
            enter: true,
        })
    }

    /// Revoke earlier work before changing any target.
    pub(super) fn revoke_picker(&mut self) -> Option<&mut picker::Dialog> {
        let Some(Modal::Open(dialog)) = &mut self.modal else {
            return None;
        };
        self.picker_generation = self.picker_generation.wrapping_add(1);
        dialog.generation = self.picker_generation;
        dialog.loading = false;
        dialog.deferred = None;
        self.capture = None;
        self.dirty = true;
        Some(dialog)
    }

    pub(super) fn request_picker(&mut self, operation: picker::Operation) -> Option<Intent> {
        if let picker::Operation::Activate(path, _) = &operation
            && self.picker_path_busy(path)
        {
            self.revoke_picker()?;
            self.report_busy_picker_path(path);
            return Some(Intent::CancelPicker);
        }
        let dialog = self.revoke_picker()?;
        dialog.loading = true;
        let generation = dialog.generation;
        self.field_error = None;
        Some(Intent::Picker(picker::Request {
            generation,
            operation,
        }))
    }

    fn picker_path_busy(&self, path: &std::path::Path) -> bool {
        self.screen
            .reserved_paths
            .iter()
            .any(|reserved| reserved.as_os_str() == path.as_os_str())
    }

    fn report_busy_picker_path(&mut self, path: &std::path::Path) {
        self.field_message(&format!(
            "Path busy with Save As — {}",
            crate::text::safe(&path.to_string_lossy())
        ));
    }

    /// Accept a worker reply only when it still belongs to the same input and dialog.
    pub fn picker_reply(&mut self, reply: picker::Reply) {
        let Some(Modal::Open(dialog)) = &mut self.modal else {
            return;
        };
        if dialog.generation != reply.generation {
            return;
        }
        dialog.loading = false;
        dialog.deferred = Some(reply.result);
        self.dirty = true;
    }

    /// Do not apply field or target changes to a picker hidden by the terminal size.
    pub(super) fn finish_picker(&mut self, layout: &LayoutSnapshot) -> Option<Intent> {
        layout.overlay?;
        let Some(Modal::Open(dialog)) = &mut self.modal else {
            return None;
        };
        let path = match dialog.deferred.take()? {
            Ok(picker::Outcome::Page { page, enter }) => {
                dialog.accept(page, enter);
                if !enter {
                    dialog.mirror_row();
                }
                self.field_error = None;
                self.dirty = true;
                return None;
            }
            Ok(picker::Outcome::Draft {
                page,
                completion,
                diagnostic,
                message,
                last,
            }) => {
                if let Some((range, replacement)) = completion
                    && let Err(error) = dialog.field.replace(range, &replacement)
                {
                    self.field_message(error);
                    return None;
                }
                if let Some(page) = page {
                    dialog.accept(page, false);
                }
                dialog.paint_checked(diagnostic.as_ref().map(|error| &error.component), last);
                self.field_error = None;
                match (diagnostic, message) {
                    (Some(error), Some(message)) => {
                        self.field_message(&format!("{message} — {}", error.message));
                    }
                    (Some(error), None) => self.field_message(&error.message),
                    (None, Some(message)) => self.field_message(message),
                    (None, None) => {}
                }
                self.dirty = true;
                return None;
            }
            Ok(picker::Outcome::File(path)) => path,
            Ok(picker::Outcome::Folder(path)) => {
                self.modal = None;
                self.field_paste = None;
                self.field_submit = None;
                // Opening a folder switches sessions: Find and the paste
                // target belong to the session being left.
                self.close_search();
                self.revoke_clipboard_target();
                return self.tab_change(Action::OpenFolder(path));
            }
            Err(error) => {
                self.field_message(&error);
                return None;
            }
        };
        let mode = dialog.mode;
        if self.picker_path_busy(&path) {
            self.report_busy_picker_path(&path);
            return None;
        }
        self.modal = None;
        self.field_paste = None;
        self.field_submit = None;
        let action = match mode {
            picker::Mode::Open => Action::Open(path),
            picker::Mode::Follow => Action::Follow(path),
            picker::Mode::Save => {
                if let Some(conflict) = self.conflict_copy.take() {
                    Action::SaveConflictCopy(conflict, path)
                } else if let Some(after) = self.guarded_path.take() {
                    Action::SaveGuard(after, Some(path))
                } else if let Some(tab) = self.path_tab.take() {
                    Action::ForTab(tab, Box::new(Action::Save(Some(path))))
                } else {
                    Action::Save(Some(path))
                }
            }
            picker::Mode::Export => Action::ExportRetained(self.path_tab.take()?, path),
            picker::Mode::SaveRemote => Action::SaveRemoteCopy(self.path_tab.take()?, path),
        };
        if mode.destination() {
            self.focus = Some(Control::Content);
            self.capture = None;
            self.dirty = true;
            Some(Intent::Editor(action))
        } else {
            self.tab_change(action)
        }
    }

    /// Request validation of the current draft without changing the relative base.
    pub(super) fn inspect_picker(&mut self, purpose: picker::Inspect) -> Option<Intent> {
        let Some(Modal::Open(dialog)) = &self.modal else {
            return None;
        };
        if dialog.field.native_only {
            if matches!(purpose, picker::Inspect::Submit) {
                self.revoke_picker();
                self.field_message("Select the native path from the list or replace it");
                return Some(Intent::CancelPicker);
            }
            return None;
        }
        if dialog.field.text.is_empty() && matches!(purpose, picker::Inspect::Submit) {
            self.revoke_picker();
            self.field_message("Enter a file or directory path");
            return Some(Intent::CancelPicker);
        }
        let operation = picker::Operation::Inspect {
            base: dialog.base.clone(),
            draft: dialog.field.text.clone(),
            mode: dialog.mode,
            purpose,
        };
        self.request_picker(operation)
    }

    /// Field edits can wait behind a paste without giving stale replies authority.
    pub(super) fn picker_edit(&mut self, edit: picker::FieldEdit) -> Option<Intent> {
        self.revoke_picker()?;
        self.edit_field(FieldEdit::Picker(edit));
        if self.field_paste.is_some() || self.field_error.is_some() {
            return Some(Intent::CancelPicker);
        }
        self.inspect_picker(picker::Inspect::Preview)
            .or(Some(Intent::CancelPicker))
    }

    /// Browse the directory of a clicked Path segment, as Enter on that
    /// directory would: list it, make it the relative base, and reset the
    /// field to it. Focus stays in the field.
    pub(super) fn picker_browse_segment(
        &mut self,
        directory: std::path::PathBuf,
    ) -> Option<Intent> {
        if let Some(Modal::Open(dialog)) = &mut self.modal {
            // Like Enter in the field: the primary button keeps acting on the
            // Path field, not on the first row of the new listing.
            dialog.field_target = true;
        }
        self.focus = Some(Control::PathField);
        self.revoke_picker_paste();
        self.request_picker(picker::Operation::Browse {
            directory,
            page: Browse::First,
            prefix: None,
            enter: true,
        })
    }

    pub(super) fn picker_select_row(&mut self) -> Option<Intent> {
        self.revoke_picker()?.mirror_row();
        self.field_error = None;
        self.revoke_picker_paste();
        self.focus = Some(Control::PickerList);
        Some(Intent::CancelPicker)
    }

    fn revoke_picker_paste(&mut self) {
        self.field_generation = self.field_generation.wrapping_add(1);
        self.field_paste = None;
        self.field_submit = None;
    }

    fn picker_page(&mut self, backwards: bool) -> Option<Intent> {
        let Some(Modal::Open(dialog)) = &self.modal else {
            return None;
        };
        let operation = picker::Operation::Browse {
            directory: dialog.directory.clone(),
            page: dialog.page_request(backwards)?,
            prefix: dialog.page.as_ref()?.prefix.clone(),
            enter: false,
        };
        self.revoke_picker_paste();
        self.request_picker(operation)
    }

    pub(super) fn picker_command(
        &mut self,
        command: Command,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        layout.overlay?;
        let Some(Modal::Open(dialog)) = &mut self.modal else {
            return None;
        };
        if self.focus == Some(Control::PathField) {
            use picker::FieldEdit as Edit;
            let edit = match command {
                Command::Backspace => Some(Edit::Backspace),
                Command::Delete => Some(Edit::Delete),
                Command::SelectAll => Some(Edit::SelectAll),
                Command::Move(Movement::Left, _) => Some(Edit::Left),
                Command::Move(Movement::Right, _) => Some(Edit::Right),
                Command::Move(Movement::Home | Movement::Start, _) => Some(Edit::Home),
                Command::Move(Movement::End | Movement::Finish, _) => Some(Edit::End),
                _ => None,
            };
            if let Some(edit) = edit {
                return self.picker_edit(edit);
            }
            if command == Command::Tab {
                if self.field_paste.is_some() {
                    return None;
                }
                let caret = dialog.field.caret;
                dialog.field_target = true;
                return self.inspect_picker(picker::Inspect::Complete(caret));
            }
        }
        let target = match command {
            Command::PickerParent => Some(Control::PickerUp),
            Command::PickerPrevious => Some(Control::PickerPrevious),
            Command::PickerNext => Some(Control::PickerNext),
            Command::SelectRow => Some(Control::PickerList),
            _ => self.focus,
        };
        match command {
            Command::Tab | Command::FocusNext | Command::FocusPrevious => {
                self.focus = layout.next(self.focus, command == Command::FocusPrevious);
                self.dirty = true;
            }
            Command::Move(movement, _) => {
                let rows = layout.list_rows() as isize;
                let delta = match movement {
                    Movement::Up => -1,
                    Movement::Down => 1,
                    Movement::PageUp => -rows,
                    Movement::PageDown => rows,
                    _ => return None,
                };
                let at_boundary = if delta < 0 {
                    dialog.highlight == 0
                } else {
                    dialog.highlight + 1 >= dialog.count()
                };
                if at_boundary
                    && matches!(movement, Movement::PageUp | Movement::PageDown)
                    && dialog.page_request(delta < 0).is_some()
                {
                    return self.picker_page(delta < 0);
                }
                let prior = dialog.highlight;
                dialog.scroll(delta);
                if dialog.highlight != prior {
                    return self.picker_select_row();
                }
                self.focus = Some(Control::PickerList);
                self.dirty = true;
            }
            Command::Activate
            | Command::Newline
            | Command::PickerParent
            | Command::PickerPrevious
            | Command::PickerNext
            | Command::SelectRow => {
                let target = target.filter(|&target| layout.contains(target))?;
                match target {
                    Control::PathCancel => return self.command(Command::Cancel, layout),
                    Control::PathField | Control::PickerOpen
                        if target == Control::PathField || dialog.field_target =>
                    {
                        dialog.field_target = true;
                        if let Some(pending) = &mut self.field_paste {
                            pending.submit = true;
                            return None;
                        }
                        return self.inspect_picker(picker::Inspect::Submit);
                    }
                    Control::PickerOpenFolder => {
                        let operation = picker::Operation::Folder(dialog.folder_target());
                        self.revoke_picker_paste();
                        return self.request_picker(operation);
                    }
                    Control::PickerUp => {
                        let operation = picker::Operation::Parent(dialog.directory.clone());
                        self.revoke_picker_paste();
                        return self.request_picker(operation);
                    }
                    Control::PickerPrevious | Control::PickerNext => {
                        return self.picker_page(target == Control::PickerPrevious);
                    }
                    Control::PickerList | Control::PickerOpen => {
                        let operation =
                            picker::Operation::Activate(dialog.selected_path()?, dialog.mode);
                        dialog.field_target = false;
                        self.revoke_picker_paste();
                        return self.request_picker(operation);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        None
    }

    pub(super) fn toggle_mark(&mut self, id: TabId) {
        if self.screen.tabs.iter().any(|t| t.id == id) {
            if !self.marked_tabs.insert(id) {
                self.marked_tabs.remove(&id);
            }
            self.focus = Some(Control::TabList);
            self.dirty = true;
        }
    }

    /// Close the marked tabs, or the highlighted one when none are marked.
    ///
    /// Each tab goes through the ordinary close guard in tab order. Cancel
    /// returns to Tabs with the remaining tabs and their marks intact.
    fn close_tabs(&mut self, highlight: TabId) -> Option<Intent> {
        let mut targets: std::collections::VecDeque<_> = self
            .screen
            .tabs
            .iter()
            .map(|tab| tab.id)
            .filter(|id| {
                if self.marked_tabs.is_empty() {
                    *id == highlight
                } else {
                    self.marked_tabs.contains(id)
                }
            })
            .collect();
        let total = targets.len();
        let first = targets.pop_front()?;
        self.modal = None;
        self.tab_close = Some(super::TabCloseBatch {
            remaining: targets,
            position: 1,
            total,
            removing: None,
        });
        self.guard_return = Some(Modal::Tabs(Some(first)));
        self.capture = None;
        self.dirty = true;
        Some(Intent::Editor(Action::Guard(After::Close(first))))
    }

    /// Close `tab` as a one-tab Tabs batch: the Tabs pane comes back after
    /// the close, or after a cancelled unsaved-changes prompt.
    pub(super) fn close_tab_from_tabs(&mut self, tab: TabId) -> Option<Intent> {
        if self.switching.is_some() || !self.screen.tabs.iter().any(|entry| entry.id == tab) {
            return None;
        }
        self.modal = None;
        self.tab_close = Some(super::TabCloseBatch {
            remaining: Default::default(),
            position: 1,
            total: 1,
            removing: None,
        });
        self.guard_return = Some(Modal::Tabs(Some(tab)));
        self.capture = None;
        self.dirty = true;
        Some(Intent::Editor(Action::Guard(After::Close(tab))))
    }

    pub(super) fn tab_label_click(
        &mut self,
        id: TabId,
        line: u16,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        let Some(Modal::Tabs(highlight)) = &mut self.modal else {
            return None;
        };
        let now = Instant::now();
        let double = self.tab_click.is_some_and(|(old, row, at)| {
            old == id && row == line && now.duration_since(at) <= CLICK_INTERVAL
        });
        self.tab_click = (!double).then_some((id, line, now));
        *highlight = Some(id);
        self.focus = Some(Control::TabList);
        self.dirty = true;
        double
            .then(|| self.tabs_command(Command::Activate, layout))
            .flatten()
    }

    pub(super) fn tabs_command(
        &mut self,
        command: Command,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        layout.overlay?;
        let Some(Modal::Tabs(highlight)) = &mut self.modal else {
            return None;
        };
        let requested = match command {
            Command::SelectRow => Some(Control::TabList),
            Command::CloseSelectedTab => Some(Control::TabListClose),
            _ => None,
        };
        if requested.is_some_and(|target| {
            !layout.contains(target)
                || command == Command::CloseSelectedTab && self.focus != Some(target)
        }) {
            return None;
        }
        match command {
            Command::Tab | Command::FocusNext | Command::FocusPrevious => {
                self.focus = layout.next(self.focus, command == Command::FocusPrevious);
                self.dirty = true;
            }
            Command::Move(movement, _) => {
                let rows = layout.list_rows() as isize;
                let delta = match movement {
                    Movement::Up => -1,
                    Movement::Down => 1,
                    Movement::PageUp => -rows,
                    Movement::PageDown => rows,
                    _ => return None,
                };
                let index = self
                    .screen
                    .tabs
                    .iter()
                    .position(|t| Some(t.id) == *highlight)
                    .unwrap_or(0);
                let next = index
                    .saturating_add_signed(delta)
                    .min(self.screen.tabs.len().saturating_sub(1));
                *highlight = self.screen.tabs.get(next).map(|t| t.id);
                self.focus = Some(Control::TabList);
                self.dirty = true;
            }
            Command::Activate
            | Command::Newline
            | Command::SelectRow
            | Command::CloseSelectedTab => {
                let target = requested.or(self.focus)?;
                if target == Control::TabListBack {
                    return self.command(Command::Cancel, layout);
                }
                let id = highlight.filter(|id| self.screen.tabs.iter().any(|tab| tab.id == *id))?;
                if !layout.contains(target) {
                    return None;
                }
                let action = match target {
                    Control::TabAll | Control::TabClear => {
                        self.marked_tabs.clear();
                        if target == Control::TabAll {
                            self.marked_tabs
                                .extend(self.screen.tabs.iter().map(|tab| tab.id));
                        } else {
                            // Clear Selection disappears once nothing is marked.
                            self.focus = Some(Control::TabAll);
                        }
                        self.dirty = true;
                        return None;
                    }
                    Control::TabMove => return self.open_move(id),
                    Control::TabList | Control::TabListSwitch => Action::Switch(id),
                    Control::TabListClose => return self.close_tabs(id),
                    Control::TabListDetails => {
                        self.open_tab_details(Some(id), true);
                        return None;
                    }
                    _ => return None,
                };
                self.modal = None;
                return self.tab_change(action);
            }
            _ => {}
        }
        None
    }

    pub(super) fn dialog_wheel(&mut self, up: bool, layout: &LayoutSnapshot) -> bool {
        if matches!(self.modal, Some(Modal::Recovery(_))) {
            for _ in 0..3 {
                self.recovery_command(
                    Command::Move(if up { Movement::Up } else { Movement::Down }, false),
                    layout,
                );
            }
            return true;
        }
        if matches!(self.modal, Some(Modal::Sessions(_))) {
            for _ in 0..3 {
                self.sessions_command(
                    Command::Move(if up { Movement::Up } else { Movement::Down }, false),
                    layout,
                );
            }
            return true;
        }
        if matches!(self.modal, Some(Modal::Tabs(_))) {
            for _ in 0..3 {
                self.tabs_command(
                    Command::Move(if up { Movement::Up } else { Movement::Down }, false),
                    layout,
                );
            }
            return true;
        }
        false
    }

    pub(super) fn dialog_click(&mut self, control: Control) -> bool {
        match (&mut self.modal, control) {
            (Some(Modal::Recovery(dialog)), Control::RecoveryRow(row)) => {
                if dialog.loading || row >= dialog.page.rows.len() {
                    return true;
                }
                dialog.highlight = row;
                dialog.revision = dialog.revision.wrapping_add(1);
                self.focus = Some(Control::RecoveryList);
                self.dirty = true;
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    /// An open failure's alert can arrive before the screen that marks its
    /// tab `!`. The mark arriving changes the layout's signature, so the
    /// frame is laid out again and **Close Tab** appears; otherwise the
    /// alert kept the buttons it was first drawn with. The same holds for
    /// Tab Details.
    #[test]
    fn close_tab_appears_when_the_mark_follows_the_alert() {
        let mut app = AppState::new();
        let marked = |attention| {
            [crate::editor::TabSummary {
                attention,
                ..crate::editor::TabSummary::sample(TabId(1), "t1.bin")
            }]
            .into_iter()
            .collect()
        };
        app.screen.tabs = marked(false);
        app.screen.tab = Some(TabId(1));
        app.screen.path = Some("/tmp/t1.bin".into());
        for modal in [
            Modal::Details(
                "Open t1.bin: Cannot open binary file".into(),
                Some(TabId(1)),
            ),
            Modal::TabDetails {
                tab: Some(TabId(1)),
                from_tabs: false,
                resolved: None,
            },
        ] {
            app.screen.tabs = marked(false);
            app.modal = Some(modal);
            let before = LayoutSnapshot::signature(&app);
            app.screen.tabs = marked(true);
            assert!(
                LayoutSnapshot::signature(&app) != before,
                "the mark did not ask for a new layout: {:?}",
                app.modal
            );
            let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
            assert!(layout.contains(Control::DetailsCloseTab));
        }
    }

    /// An alert, or Tab Details, about a tab marked `!` offers **Close Tab**
    /// between Dismiss (or Close) and Retry refresh. It dismisses the dialog
    /// and closes that tab through the normal guard. Without the mark, or on
    /// About, there is no Close Tab.
    #[test]
    fn dialogs_about_a_failed_tab_offer_close_tab() {
        let area = Rect::new(0, 0, 80, 24);
        let mut app = AppState::new();
        let marked = |flags: [bool; 2]| {
            (1..=2)
                .map(|id| crate::editor::TabSummary {
                    attention: flags[id as usize - 1],
                    ..crate::editor::TabSummary::sample(TabId(id), &format!("t{id}.txt"))
                })
                .collect()
        };
        app.screen.tabs = marked([false, false]);
        app.screen.tab = Some(TabId(1));
        app.screen.path = Some("/tmp/t1.txt".into());
        app.modal = Some(Modal::Details(
            "Open t1.txt: Cannot open binary file".into(),
            Some(TabId(1)),
        ));
        app.focus = Some(Control::DetailsClose);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        assert!(!layout.contains(Control::DetailsCloseTab));

        // An alert not about a tab never offers it, even over a `!` tab.
        app.screen.tabs = marked([true, false]);
        app.modal = Some(Modal::Details("Recovery: storage is full".into(), None));
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        assert!(!layout.contains(Control::DetailsCloseTab));
        app.modal = Some(Modal::Details(
            "Open t1.txt: Cannot open binary file".into(),
            Some(TabId(1)),
        ));
        let layout = LayoutSnapshot::for_app(area, &app, 2);
        app.sync_layout(&layout);
        let xs: Vec<u16> = [
            Control::DetailsClose,
            Control::DetailsCloseTab,
            Control::RetryRefresh,
        ]
        .map(|control| layout.target_area(control).expect("button").x)
        .to_vec();
        assert!(xs.windows(2).all(|pair| pair[0] < pair[1]), "{xs:?}");
        // Tab visits it after Dismiss.
        app.command(Command::FocusNext, &layout);
        assert_eq!(app.focus, Some(Control::DetailsCloseTab));
        let intent = app.command(Command::Activate, &layout);
        assert!(app.modal.is_none(), "{:?}", app.modal);
        assert!(matches!(
            intent,
            Some(Intent::Editor(Action::Guard(After::Close(TabId(1)))))
        ));

        // Tab Details about a parked `!` tab closes that tab.
        app.screen.tabs = marked([true, true]);
        app.modal = Some(Modal::TabDetails {
            tab: Some(TabId(2)),
            from_tabs: false,
            resolved: None,
        });
        app.focus = Some(Control::DetailsCloseTab);
        let layout = LayoutSnapshot::for_app(area, &app, 3);
        app.sync_layout(&layout);
        assert!(matches!(
            app.command(Command::Activate, &layout),
            Some(Intent::Editor(Action::Guard(After::Close(TabId(2)))))
        ));

        app.modal = Some(Modal::About {
            settings_focus: None,
        });
        let layout = LayoutSnapshot::for_app(area, &app, 4);
        assert!(!layout.contains(Control::DetailsCloseTab));
    }

    /// Queued open failures each name their own tab: Close Tab on the alert
    /// about t1 closes t1, though t2 is active.
    #[test]
    fn close_tab_on_a_queued_alert_closes_the_tab_it_names() {
        let area = Rect::new(0, 0, 80, 24);
        let mut app = AppState::new();
        app.screen.tabs = (1..=2)
            .map(|id| crate::editor::TabSummary {
                attention: true,
                ..crate::editor::TabSummary::sample(TabId(id), &format!("t{id}.bin"))
            })
            .collect();
        app.screen.tab = Some(TabId(2));
        app.screen.path = Some("/tmp/t2.bin".into());
        app.event(Event::TabOpenFailed(
            TabId(1),
            "t1.bin: Cannot open binary file".into(),
        ));
        app.event(Event::TabOpenFailed(
            TabId(2),
            "t2.bin: Cannot open binary file".into(),
        ));
        assert!(matches!(
            &app.modal,
            Some(Modal::Details(text, Some(TabId(1)))) if text.starts_with("t1.bin")
        ));
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.sync_layout(&layout);
        app.focus = Some(Control::DetailsCloseTab);
        assert!(matches!(
            app.command(Command::Activate, &layout),
            Some(Intent::Editor(Action::Guard(After::Close(TabId(1)))))
        ));
    }

    /// Close Tab from Tabs → Details returns to Tabs if the unsaved-changes
    /// prompt is cancelled, as Tabs' own Close does.
    #[test]
    fn close_tab_from_tab_details_returns_to_tabs() {
        let (mut app, _) = tabs_app();
        app.screen.tabs = app
            .screen
            .tabs
            .iter()
            .map(|tab| crate::editor::TabSummary {
                attention: tab.id == TabId(2),
                modified: tab.id == TabId(2),
                ..tab.clone()
            })
            .collect();
        app.open_tab_details(Some(TabId(2)), true);
        let area = Rect::new(0, 0, 80, 24);
        let layout = LayoutSnapshot::for_app(area, &app, 2);
        app.sync_layout(&layout);
        app.focus = Some(Control::DetailsCloseTab);
        assert!(matches!(
            app.command(Command::Activate, &layout),
            Some(Intent::Editor(Action::Guard(After::Close(TabId(2)))))
        ));
        app.expect_guard_for(50, After::Close(TabId(2)));
        app.event(Event::Guard(50, After::Close(TabId(2)), true));
        let layout = LayoutSnapshot::for_app(area, &app, 3);
        app.sync_layout(&layout);
        app.command(Command::Cancel, &layout);
        assert!(matches!(app.modal, Some(Modal::Tabs(_))), "{:?}", app.modal);
    }

    /// Three clean tabs with the first one highlighted in Tabs.
    fn tabs_app() -> (AppState, LayoutSnapshot) {
        let mut app = AppState::new();
        app.screen.tabs = (1..=3)
            .map(|id| crate::editor::TabSummary::sample(TabId(id), &format!("t{id}.txt")))
            .collect();
        app.screen.tab = Some(TabId(1));
        app.modal = Some(Modal::Tabs(Some(TabId(1))));
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        app.sync_layout(&layout);
        (app, layout)
    }

    fn press_close(app: &mut AppState, layout: &LayoutSnapshot) -> Option<Intent> {
        app.focus = Some(Control::TabListClose);
        app.command(Command::Activate, layout)
    }

    /// U5. Close Tab(s) closes the marked tabs in order through the normal
    /// guard. Cancel stops the batch and returns to Tabs with later marks kept.
    #[test]
    fn close_tabs_runs_the_marked_batch_and_stops_on_cancel() {
        let (mut app, layout) = tabs_app();
        app.marked_tabs.extend([TabId(3), TabId(1), TabId(2)]);
        let Some(Intent::Editor(Action::Guard(After::Close(first)))) =
            press_close(&mut app, &layout)
        else {
            panic!("the first marked tab is guarded");
        };
        assert_eq!(first, TabId(1));
        app.expect_guard_for(10, After::Close(first));
        let Some(Intent::Sequence(steps)) = app.event(Event::Proceed(10, After::Close(first)))
        else {
            panic!("a clean tab closes and the next one is guarded");
        };
        assert!(matches!(
            steps.as_slice(),
            [
                Intent::Editor(Action::RemoveTab(TabId(1))),
                Intent::Editor(Action::Guard(After::Close(TabId(2)))),
            ]
        ));
        let batch = app.tab_close.as_ref().unwrap();
        assert_eq!((batch.position, batch.total), (2, 3));

        // The second tab has unsaved edits: the normal prompt shows progress.
        app.screen.tabs = app.screen.tabs[1..].into();
        app.expect_guard_for(11, After::Close(TabId(2)));
        assert!(
            app.event(Event::Guard(11, After::Close(TabId(2)), true))
                .is_none()
        );
        assert!(matches!(
            app.modal,
            Some(Modal::Confirm(After::Close(TabId(2)), None))
        ));
        let area = Rect::new(0, 0, 80, 24);
        let layout = LayoutSnapshot::for_app(area, &app, 2);
        app.sync_layout(&layout);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::render(frame, &app, &layout))
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("Close 2 of 3 — t2.txt"), "{screen}");

        app.focus = Some(Control::ConfirmCancel);
        app.command(Command::Activate, &layout);
        assert!(matches!(app.modal, Some(Modal::Tabs(Some(TabId(2))))));
        assert!(app.tab_close.is_none(), "Cancel abandons the rest");
        assert!(app.marked_tabs.contains(&TabId(2)) && app.marked_tabs.contains(&TabId(3)));
    }

    /// U5. Discard continues the batch, a vanished target is skipped, and the
    /// last close ends it. With no marks only the highlighted tab closes.
    #[test]
    fn close_tabs_skips_vanished_targets_and_defaults_to_the_highlight() {
        let (mut app, layout) = tabs_app();
        app.marked_tabs.extend([TabId(1), TabId(2), TabId(3)]);
        press_close(&mut app, &layout);
        app.expect_guard_for(20, After::Close(TabId(1)));
        // A peer moved t2 away while t1 was being closed.
        app.screen.tabs = [app.screen.tabs[0].clone(), app.screen.tabs[2].clone()].into();
        let Some(Intent::Sequence(steps)) = app.event(Event::Proceed(20, After::Close(TabId(1))))
        else {
            panic!("the batch continues");
        };
        assert!(matches!(
            steps.as_slice(),
            [_, Intent::Editor(Action::Guard(After::Close(TabId(3))))]
        ));
        assert_eq!(app.tab_close.as_ref().unwrap().position, 3);
        // Discarding the last one finishes: only the removal remains.
        app.expect_guard_for(21, After::Close(TabId(3)));
        assert!(matches!(
            app.event(Event::Proceed(21, After::Close(TabId(3)))),
            Some(Intent::Editor(Action::RemoveTab(TabId(3))))
        ));
        // The batch waits only for its final removal to land.
        let batch = app.tab_close.as_ref().unwrap();
        assert_eq!(batch.removing, Some(TabId(3)));
        let mut screen = app.screen.clone();
        screen.tabs = screen.tabs[..1].into();
        app.update(screen, false);
        assert!(app.tab_close.is_none());

        let (mut app, layout) = tabs_app();
        if let Some(Modal::Tabs(highlight)) = &mut app.modal {
            *highlight = Some(TabId(2));
        }
        assert!(matches!(
            press_close(&mut app, &layout),
            Some(Intent::Editor(Action::Guard(After::Close(TabId(2)))))
        ));
        app.expect_guard_for(30, After::Close(TabId(2)));
        assert!(matches!(
            app.event(Event::Proceed(30, After::Close(TabId(2)))),
            Some(Intent::Editor(Action::RemoveTab(TabId(2))))
        ));
    }

    /// U5. Escape at a batch prompt stops the batch like Cancel, and a live
    /// stream's confirmation also shows the batch progress.
    #[test]
    fn close_tabs_escape_stops_and_stream_prompt_shows_progress() {
        let (mut app, layout) = tabs_app();
        app.marked_tabs.extend([TabId(1), TabId(2)]);
        press_close(&mut app, &layout);
        app.expect_guard_for(40, After::Close(TabId(1)));
        assert!(
            app.event(Event::StreamGuard(
                40,
                After::Close(TabId(1)),
                "Discard the live stream?".into()
            ))
            .is_none()
        );
        let area = Rect::new(0, 0, 80, 24);
        let layout = LayoutSnapshot::for_app(area, &app, 2);
        app.sync_layout(&layout);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::render(frame, &app, &layout))
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("Close 1 of 2"), "{screen}");
        assert!(screen.contains("Discard the live stream?"), "{screen}");
        app.command(Command::Cancel, &layout);
        assert!(matches!(app.modal, Some(Modal::Tabs(Some(TabId(1))))));
        assert!(app.tab_close.is_none());
        assert!(app.marked_tabs.contains(&TabId(1)) && app.marked_tabs.contains(&TabId(2)));
    }

    /// Assert the Tabs pane is back with `tab` highlighted, Close focused and
    /// the marks kept.
    fn assert_back_in_tabs(app: &AppState, tab: TabId, marks: &[TabId]) {
        assert!(
            matches!(app.modal, Some(Modal::Tabs(Some(id))) if id == tab),
            "{:?}",
            app.modal
        );
        assert_eq!(app.focus, Some(Control::TabListClose));
        assert!(marks.iter().all(|id| app.marked_tabs.contains(id)));
        assert!(app.tab_close.is_none());
    }

    /// Start a two-tab batch and fail the first tab's guarded save.
    fn failed_batch_save() -> (AppState, LayoutSnapshot) {
        let (mut app, layout) = tabs_app();
        app.marked_tabs.extend([TabId(1), TabId(2)]);
        press_close(&mut app, &layout);
        app.expect_guard_for(50, After::Close(TabId(1)));
        app.event(Event::Guard(50, After::Close(TabId(1)), true));
        assert!(matches!(
            app.event(Event::Saved(
                TabId(1),
                crate::editor::SaveResult::Failed,
                "disk full".into()
            )),
            Some(Intent::Editor(Action::CancelGuard))
        ));
        assert!(matches!(app.modal, Some(Modal::SaveError(_))));
        let layout = LayoutSnapshot::for_app(layout.area, &app, 2);
        app.sync_layout(&layout);
        (app, layout)
    }

    /// Keys scroll a dialog's text, Home returns to its top, and the next
    /// dialog starts at its top: a scrolled save error once hid the first
    /// line of the Replace All confirmation.
    #[test]
    fn dialog_text_scroll_resets_for_the_next_dialog() {
        use crate::command::Movement;
        let (mut app, layout) = failed_batch_save();
        app.command(Command::Move(Movement::End, false), &layout);
        app.command(Command::Move(Movement::Down, false), &layout);
        assert_eq!(app.help_scroll, 2);
        app.command(Command::Move(Movement::Home, false), &layout);
        assert_eq!(app.help_scroll, 0);
        app.command(Command::Move(Movement::Down, false), &layout);
        assert_eq!(app.help_scroll, 1);
        // The same dialog keeps its position across frames.
        let layout = LayoutSnapshot::for_app(layout.area, &app, 3);
        app.sync_layout(&layout);
        assert_eq!(app.help_scroll, 1);

        app.modal = Some(Modal::Details("next".into(), None));
        let layout = LayoutSnapshot::for_app(layout.area, &app, 4);
        app.sync_layout(&layout);
        assert_eq!(app.help_scroll, 0);
    }

    /// U5. Dismissing a save error that stopped a batch, by Escape or its
    /// Cancel button, returns to Tabs with the stopped tab highlighted.
    #[test]
    fn dismissing_a_close_error_returns_to_tabs() {
        let (mut app, layout) = failed_batch_save();
        app.command(Command::Cancel, &layout);
        assert_back_in_tabs(&app, TabId(1), &[TabId(1), TabId(2)]);

        let (mut app, layout) = failed_batch_save();
        app.focus = Some(Control::PathCancel);
        app.command(Command::Activate, &layout);
        assert_back_in_tabs(&app, TabId(1), &[TabId(1), TabId(2)]);

        // Save As continues the error's own flow and does not reopen Tabs.
        let (mut app, layout) = failed_batch_save();
        app.command(Command::SaveAs, &layout);
        assert!(matches!(app.modal, Some(Modal::Open(_))));
        app.command(Command::Cancel, &layout);
        assert!(!matches!(app.modal, Some(Modal::Tabs(_))));

        // A single close from Tabs returns the same way.
        let (mut app, layout) = tabs_app();
        if let Some(Modal::Tabs(highlight)) = &mut app.modal {
            *highlight = Some(TabId(3));
        }
        press_close(&mut app, &layout);
        app.expect_guard_for(60, After::Close(TabId(3)));
        app.event(Event::PersistenceFailed(
            TabId(3),
            After::Close(TabId(3)),
            "recovery store unavailable".into(),
        ));
        assert!(matches!(app.modal, Some(Modal::PersistenceError(_))));
        let layout = LayoutSnapshot::for_app(layout.area, &app, 3);
        app.sync_layout(&layout);
        app.focus = Some(Control::RecoveryErrorCancel);
        app.command(Command::Activate, &layout);
        assert_back_in_tabs(&app, TabId(3), &[]);

        // Retry continues the close instead of reopening Tabs.
        let layout = LayoutSnapshot::for_app(layout.area, &app, 4);
        app.sync_layout(&layout);
        assert!(matches!(
            press_close(&mut app, &layout),
            Some(Intent::Editor(Action::Guard(After::Close(TabId(3)))))
        ));
        app.expect_guard_for(61, After::Close(TabId(3)));
        app.event(Event::PersistenceFailed(
            TabId(3),
            After::Close(TabId(3)),
            "recovery store unavailable".into(),
        ));
        let layout = LayoutSnapshot::for_app(layout.area, &app, 5);
        app.sync_layout(&layout);
        app.focus = Some(Control::RecoveryErrorRetry);
        assert!(matches!(
            app.command(Command::Activate, &layout),
            Some(Intent::Editor(Action::Guard(After::Close(TabId(3)))))
        ));
        assert!(app.modal.is_none());
        // A later, unrelated error does not reopen Tabs.
        app.event(Event::OpenFailed("missing.txt was removed".into()));
        assert!(matches!(app.modal, Some(Modal::Details(..))));
        app.command(Command::Cancel, &layout);
        assert!(app.modal.is_none(), "{:?}", app.modal);
    }

    /// U5. A busy refusal in the middle of a batch is shown as an error, and
    /// dismissing it returns to Tabs. An error unrelated to a Tabs close
    /// does not open Tabs.
    #[test]
    fn busy_refusal_in_a_batch_returns_to_tabs_and_other_errors_do_not() {
        let (mut app, layout) = tabs_app();
        app.marked_tabs.extend([TabId(1), TabId(2)]);
        press_close(&mut app, &layout);
        app.expect_guard_for(70, After::Close(TabId(1)));
        app.event(Event::Proceed(70, After::Close(TabId(1))));
        app.event(Event::Failure(
            "Busy: input rejected; retry when ready".into(),
        ));
        assert!(matches!(app.modal, Some(Modal::Details(..))));
        app.command(Command::Cancel, &layout);
        assert_back_in_tabs(&app, TabId(2), &[TabId(1), TabId(2)]);

        // Keep Editing on a scratch conflict returns too; Keep Separate
        // Scratch continues its own flow.
        for (choice, back) in [
            (Control::KeepEditing, true),
            (Control::KeepSeparateScratch, false),
        ] {
            let (mut app, layout) = tabs_app();
            app.marked_tabs.insert(TabId(2));
            press_close(&mut app, &layout);
            app.expect_guard_for(80, After::Close(TabId(2)));
            let conflict = crate::editor::NamedConflict::sample(TabId(2));
            app.event(Event::ScratchConflict(conflict, "changed on disk".into()));
            let layout = LayoutSnapshot::for_app(layout.area, &app, 2);
            app.sync_layout(&layout);
            app.focus = Some(choice);
            app.command(Command::Activate, &layout);
            assert_eq!(
                matches!(app.modal, Some(Modal::Tabs(_))),
                back,
                "{choice:?}"
            );
            if back {
                assert_back_in_tabs(&app, TabId(2), &[TabId(2)]);
            }
        }

        // A named file's save conflict: Keep Editing and Escape return;
        // Open Saved Version continues its own flow.
        for (choice, back) in [
            (Some(Control::KeepEditing), true),
            (None, true),
            (Some(Control::OpenSavedVersion), false),
        ] {
            let (mut app, layout) = tabs_app();
            press_close(&mut app, &layout);
            app.expect_guard_for(90, After::Close(TabId(1)));
            app.event(Event::Guard(90, After::Close(TabId(1)), true));
            let conflict = crate::editor::NamedConflict::sample(TabId(1));
            app.event(Event::Saved(
                TabId(1),
                crate::editor::SaveResult::Conflict(conflict),
                "changed on disk".into(),
            ));
            assert!(matches!(app.modal, Some(Modal::SaveConflict(..))));
            let layout = LayoutSnapshot::for_app(layout.area, &app, 2);
            app.sync_layout(&layout);
            match choice {
                Some(control) => {
                    app.focus = Some(control);
                    app.command(Command::Activate, &layout);
                }
                None => {
                    app.command(Command::Cancel, &layout);
                }
            }
            assert_eq!(
                matches!(app.modal, Some(Modal::Tabs(_))),
                back,
                "{choice:?}"
            );
            if back {
                assert_back_in_tabs(&app, TabId(1), &[]);
            }
        }

        let mut app = AppState::new();
        app.event(Event::Failure("open failed".into()));
        app.command(Command::Cancel, &layout);
        assert!(app.modal.is_none());
    }

    /// U5. A close started from the workspace while a batch waits on its
    /// final removal does not inherit the batch's return to Tabs.
    #[test]
    fn workspace_close_after_a_batch_does_not_reopen_tabs() {
        for fail in [false, true] {
            let (mut app, layout) = tabs_app();
            app.marked_tabs.insert(TabId(2));
            press_close(&mut app, &layout);
            app.expect_guard_for(120, After::Close(TabId(2)));
            app.event(Event::Proceed(120, After::Close(TabId(2))));
            // Before the removal shows, the workspace closes tab 3.
            app.expect_guard_for(121, After::Close(TabId(3)));
            if fail {
                app.event(Event::PersistenceFailed(
                    TabId(3),
                    After::Close(TabId(3)),
                    "recovery store unavailable".into(),
                ));
            } else {
                app.event(Event::Guard(121, After::Close(TabId(3)), true));
            }
            let layout = LayoutSnapshot::for_app(layout.area, &app, 2);
            app.sync_layout(&layout);
            app.command(Command::Cancel, &layout);
            assert!(
                !matches!(app.modal, Some(Modal::Tabs(_))),
                "fail={fail}: {:?}",
                app.modal
            );
        }
    }

    /// U5. At 40×8 the batch progress and a long stream name share one line,
    /// so the destructive warning stays fully visible.
    #[test]
    fn compact_stream_prompt_keeps_its_warning() {
        let (mut app, layout) = tabs_app();
        app.marked_tabs.extend([TabId(1), TabId(2)]);
        press_close(&mut app, &layout);
        app.expect_guard_for(110, After::Close(TabId(1)));
        app.event(Event::StreamGuard(
            110,
            After::Close(TabId(1)),
            "build-output-from-the-nightly-pipeline.log\n\
             Stop capture and discard retained stream history?"
                .into(),
        ));
        let area = Rect::new(0, 0, 40, 8);
        let layout = LayoutSnapshot::for_app(area, &app, 2);
        app.sync_layout(&layout);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 8)).unwrap();
        terminal
            .draw(|frame| crate::ui::render(frame, &app, &layout))
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        for words in ["Close 1 of 2", "Stop capture", "discard", "history?"] {
            assert!(screen.contains(words), "{words}: {screen}");
        }
    }

    /// U5. When the last removal fails, dismissing the error still returns
    /// to Tabs; once the removal lands, a later error does not.
    #[test]
    fn failed_final_removal_returns_to_tabs() {
        let (mut app, layout) = tabs_app();
        app.marked_tabs.insert(TabId(2));
        press_close(&mut app, &layout);
        app.expect_guard_for(100, After::Close(TabId(2)));
        assert!(matches!(
            app.event(Event::Proceed(100, After::Close(TabId(2)))),
            Some(Intent::Editor(Action::RemoveTab(TabId(2))))
        ));
        app.event(Event::Failure("recovery checkpoint in progress".into()));
        app.command(Command::Cancel, &layout);
        assert_back_in_tabs(&app, TabId(2), &[TabId(2)]);

        let (mut app, layout) = tabs_app();
        press_close(&mut app, &layout);
        app.expect_guard_for(101, After::Close(TabId(1)));
        app.event(Event::Proceed(101, After::Close(TabId(1))));
        let mut screen = app.screen.clone();
        screen.tabs = screen.tabs[1..].into();
        screen.tab = Some(TabId(2));
        app.update(screen, false);
        app.event(Event::Failure("open failed".into()));
        app.command(Command::Cancel, &layout);
        assert!(app.modal.is_none(), "{:?}", app.modal);
    }

    /// F1. Open Folder targets a typed path, else the highlighted folder, else
    /// the browsed folder, and a checked reply opens a folder session.
    #[test]
    fn open_folder_targets_and_reply() {
        let mut app = AppState::new();
        app.open_picker(picker::Mode::Open, None, None);
        let Some(Modal::Open(dialog)) = &mut app.modal else {
            panic!("picker");
        };
        let mut page = picker::Page::files("/tmp/project".into(), &["a.txt"]);
        page.entries.insert(0, picker::Entry::folder("src"));
        dialog.accept(page, true);
        assert_eq!(dialog.folder_target(), PathBuf::from("/tmp/project/src"));
        dialog.highlight = 1;
        dialog.mirror_row();
        assert_eq!(dialog.folder_target(), PathBuf::from("/tmp/project"));
        app.picker_edit(picker::FieldEdit::Text("/var/data".into()));
        let Some(Modal::Open(dialog)) = &app.modal else {
            panic!("picker");
        };
        assert_eq!(dialog.folder_target(), PathBuf::from("/var/data"));

        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        app.focus = Some(Control::PickerOpenFolder);
        let Some(Intent::Picker(request)) = app.command(Command::Activate, &layout) else {
            panic!("Open Folder asks the picker to check the folder");
        };
        assert!(
            matches!(&request.operation, picker::Operation::Folder(path) if path == std::path::Path::new("/var/data"))
        );
        app.picker_reply(picker::Reply {
            generation: request.generation,
            result: Ok(picker::Outcome::Folder("/var/data".into())),
        });
        assert!(matches!(
            app.finish_picker(&layout),
            Some(Intent::Editor(Action::OpenFolder(path))) if path == std::path::Path::new("/var/data")
        ));
        assert!(app.modal.is_none());
    }

    /// Open Folder switches the window to another session, as Sessions >
    /// Switch and New session do, so it closes Find and revokes the paste
    /// target first: neither belongs to the session being opened.
    #[test]
    fn open_folder_closes_find_like_other_session_switches() {
        let mut app = AppState::new();
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        app.command(Command::Find, &layout);
        assert!(app.search.open, "Find opened");
        app.open_picker(picker::Mode::Open, None, None);
        let Some(Modal::Open(dialog)) = &mut app.modal else {
            panic!("picker");
        };
        dialog.accept(picker::Page::files("/tmp/project".into(), &[]), true);
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 2);
        app.focus = Some(Control::PickerOpenFolder);
        let Some(Intent::Picker(request)) = app.command(Command::Activate, &layout) else {
            panic!("Open Folder asks the picker to check the folder");
        };
        app.picker_reply(picker::Reply {
            generation: request.generation,
            result: Ok(picker::Outcome::Folder("/tmp/project".into())),
        });
        assert!(matches!(
            app.finish_picker(&layout),
            Some(Intent::Editor(Action::OpenFolder(_)))
        ));
        assert!(!app.search.open, "Find stayed open over the new session");
    }

    /// Run a picker request on the real file system and deliver its reply.
    fn run_picker(app: &mut AppState, intent: Option<Intent>) {
        if let Some(Intent::Picker(request)) = intent {
            let result = picker::read(&request, &crate::document::Cancellation::default())
                .map_err(|error| error.to_string());
            app.picker_reply(picker::Reply {
                generation: request.generation,
                result,
            });
        }
    }

    /// F07, F12 / T11. Open Folder after the asynchronous preview of a typed
    /// path opens the typed folder: a relative path is not resolved a second
    /// time from the previewed folder, and a path whose `link/..` means
    /// different folders lexically and on disk is checked as the session
    /// would store it, so an absent lexical folder keeps the picker open.
    #[test]
    fn open_folder_opens_the_typed_folder_after_its_preview() {
        let fixture = tempfile::tempdir().unwrap();
        let base = fixture.path();
        std::fs::create_dir_all(base.join("docs/docs")).unwrap();
        std::fs::write(base.join("docs/intended.txt"), "").unwrap();
        std::fs::write(base.join("docs/docs/wrong.txt"), "").unwrap();
        let mut app = AppState::new();
        app.set_launch_directory(base.to_path_buf());
        let intent = app.open_picker(picker::Mode::Open, None, None);
        run_picker(&mut app, intent);
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        app.finish_picker(&layout);
        app.picker_edit(picker::FieldEdit::SelectAll);
        let intent = app.picker_edit(picker::FieldEdit::Text("docs".into()));
        run_picker(&mut app, intent);
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        assert!(app.finish_picker(&layout).is_none());
        let Some(Modal::Open(dialog)) = &app.modal else {
            panic!("picker");
        };
        assert_eq!(
            dialog.directory,
            base.join("docs"),
            "the preview shows docs/"
        );
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        app.focus = Some(Control::PickerOpenFolder);
        let intent = app.command(Command::Activate, &layout);
        run_picker(&mut app, intent);
        let opened = app.finish_picker(&layout);
        assert!(
            matches!(
                &opened,
                Some(Intent::Editor(Action::OpenFolder(path))) if *path == base.join("docs")
            ),
            "{opened:?} {:?}",
            app.field_error
        );

        // `link/../picked`: on disk it is physical/picked, lexically base/picked.
        std::fs::create_dir_all(base.join("physical/target")).unwrap();
        std::fs::create_dir_all(base.join("physical/picked")).unwrap();
        std::fs::write(base.join("physical/picked/listed.txt"), "").unwrap();
        std::os::unix::fs::symlink("physical/target", base.join("link")).unwrap();
        let typed = format!("{}/link/../picked", base.display());
        let intent = app.open_picker(picker::Mode::Open, None, None);
        run_picker(&mut app, intent);
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        app.finish_picker(&layout);
        app.picker_edit(picker::FieldEdit::SelectAll);
        let intent = app.picker_edit(picker::FieldEdit::Text(typed));
        run_picker(&mut app, intent);
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        assert!(app.finish_picker(&layout).is_none());
        let Some(Modal::Open(dialog)) = &app.modal else {
            panic!("picker");
        };
        assert!(
            dialog
                .page
                .as_ref()
                .is_some_and(|page| page.entries.iter().any(|entry| entry.name == "listed.txt")),
            "the preview follows the link on disk"
        );
        app.focus = Some(Control::PickerOpenFolder);
        let intent = app.command(Command::Activate, &layout);
        run_picker(&mut app, intent);
        assert!(app.finish_picker(&layout).is_none());
        assert!(
            matches!(app.modal, Some(Modal::Open(_))),
            "the picker stays open"
        );
        assert_eq!(app.field_error.as_deref(), Some("picked is not a folder"));
    }

    /// Each intent that changes the selected target invalidates older in-flight replies.
    #[test]
    fn picker_edits_selection_and_reopening_revoke_deferred_work() {
        let mut app = AppState::new();
        app.open_picker(picker::Mode::Open, None, None);
        let old = app.picker_generation;
        app.picker_edit(picker::FieldEdit::Text("edit".into()));
        for generation in [old, app.picker_generation] {
            if generation != old {
                app.picker_select_row();
            }
            app.picker_reply(picker::Reply {
                generation,
                result: Ok(picker::Outcome::File("/tmp/obsolete".into())),
            });
            assert!(matches!(&app.modal, Some(Modal::Open(dialog)) if dialog.deferred.is_none()));
        }
        let previous = app.picker_generation;
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        assert!(matches!(
            app.command(Command::Cancel, &layout),
            Some(Intent::CancelPicker)
        ));
        app.open_picker(picker::Mode::Save, Some(TabId(2)), None);
        app.picker_reply(picker::Reply {
            generation: previous,
            result: Ok(picker::Outcome::File("/tmp/obsolete".into())),
        });
        assert!(
            matches!(&app.modal, Some(Modal::Open(dialog)) if dialog.mode == picker::Mode::Save && dialog.deferred.is_none())
        );
    }

    /// A completion reply cannot change the draft before the hidden picker becomes usable again.
    #[test]
    fn picker_delays_completion_during_resize_and_keeps_the_draft_on_navigation_failure() {
        let mut app = AppState::new();
        app.set_launch_directory("/tmp".into());
        app.open_picker(picker::Mode::Save, Some(TabId(2)), None);
        app.picker_edit(picker::FieldEdit::SelectAll);
        app.picker_edit(picker::FieldEdit::Text("dr".into()));
        app.inspect_picker(picker::Inspect::Complete(2));
        app.picker_reply(picker::Reply {
            generation: app.picker_generation,
            result: Ok(picker::Outcome::Draft {
                page: None,
                completion: Some((0..2, "draft.txt".into())),
                diagnostic: None,
                message: None,
                last: None,
            }),
        });
        let tiny = LayoutSnapshot::for_app(Rect::new(0, 0, 39, 7), &app, 1);
        assert!(app.tick(Duration::ZERO, &tiny).is_none());
        assert!(matches!(&app.modal, Some(Modal::Open(dialog)) if dialog.field.text == "dr"));
        let fits = LayoutSnapshot::for_app(Rect::new(0, 0, 40, 8), &app, 2);
        assert!(app.tick(Duration::ZERO, &fits).is_none());
        assert!(
            matches!(&app.modal, Some(Modal::Open(dialog)) if dialog.field.text == "draft.txt")
        );
        app.focus = Some(Control::PickerUp);
        assert!(matches!(
            app.picker_command(Command::Activate, &fits),
            Some(Intent::Picker(_))
        ));
        app.picker_reply(picker::Reply {
            generation: app.picker_generation,
            result: Err("Directory disappeared".into()),
        });
        assert!(app.tick(Duration::ZERO, &fits).is_none());
        assert_eq!(app.field_error.as_deref(), Some("Directory disappeared"));
        assert!(
            matches!(&app.modal, Some(Modal::Open(dialog)) if dialog.field.text == "draft.txt")
        );
    }

    /// Destination dialogs start in the launch directory even with a named tab elsewhere.
    #[test]
    fn picker_destinations_use_the_launch_directory() {
        let mut app = AppState::new();
        app.set_launch_directory("/tmp/launch".into());
        app.screen.path = Some("/tmp/work/open.txt".into());
        for mode in [picker::Mode::Save, picker::Mode::Export] {
            app.open_picker(mode, Some(TabId(2)), None);
            app.picker_edit(picker::FieldEdit::SelectAll);
            app.picker_edit(picker::FieldEdit::Text("bare.txt".into()));
            assert!(matches!(
                app.inspect_picker(picker::Inspect::Submit),
                Some(Intent::Picker(picker::Request {
                    operation: picker::Operation::Inspect { base, draft, mode: actual, .. }, ..
                })) if base == std::path::Path::new("/tmp/launch") && draft == "bare.txt" && actual == mode
            ));
        }
    }

    /// A busy Save As destination revokes any older picker reply and keeps field input.
    #[test]
    fn reserved_picker_destination_revokes_earlier_reply() {
        let mut app = AppState::new();
        let path = PathBuf::from("/tmp/pending-save");
        app.screen.reserved_paths = vec![Arc::from(path.as_path())].into();
        let mut dialog = picker::Dialog::new(PathBuf::from("/tmp"), picker::Mode::Open);
        dialog.field.text = "pending-save".into();
        app.modal = Some(Modal::Open(Box::new(dialog)));
        app.focus = Some(Control::PathField);
        assert!(matches!(
            app.request_picker(picker::Operation::Activate(
                "/tmp/old".into(),
                picker::Mode::Open
            )),
            Some(Intent::Picker(_))
        ));
        assert!(matches!(
            app.request_picker(picker::Operation::Activate(path, picker::Mode::Open)),
            Some(Intent::CancelPicker)
        ));
        app.picker_reply(picker::Reply {
            generation: 1,
            result: Ok(picker::Outcome::File("/tmp/old".into())),
        });
        assert!(
            matches!(&app.modal, Some(Modal::Open(dialog)) if dialog.field.text == "pending-save" && dialog.deferred.is_none())
        );
        assert!(
            app.field_error
                .as_deref()
                .unwrap()
                .contains("busy with Save As")
        );
    }
    /// A departed tab can return before the next guard. Skipping emits no removal.
    #[test]
    fn close_skips_departed_tab_without_a_remove_action() {
        let (mut app, layout) = tabs_app();
        app.marked_tabs.extend([TabId(1), TabId(2)]);
        press_close(&mut app, &layout);
        app.expect_guard_for(10, After::Close(TabId(1)));
        assert!(matches!(
            app.event(Event::CloseSkipped(10, TabId(1))),
            Some(Intent::Editor(Action::Guard(After::Close(TabId(2)))))
        ));
        app.expect_guard_for(11, After::Close(TabId(2)));
        assert!(app.event(Event::CloseSkipped(11, TabId(2))).is_none());
        assert!(app.tab_close.is_none());
    }

    /// A failed removal returns to the tab the worker failed to close.
    #[test]
    fn batch_removal_failure_highlights_the_failed_tab() {
        let (mut app, layout) = tabs_app();
        app.marked_tabs.extend([TabId(1), TabId(2)]);
        press_close(&mut app, &layout);
        app.expect_guard_for(10, After::Close(TabId(1)));
        assert!(matches!(
            app.event(Event::Proceed(10, After::Close(TabId(1)))),
            Some(Intent::Sequence(_))
        ));
        app.expect_guard_for(12, After::Close(TabId(2)));
        app.event(Event::RemoveFailed(
            TabId(1),
            "peer checkpoint changed".into(),
        ));
        app.command(Command::Cancel, &layout);
        assert_back_in_tabs(&app, TabId(1), &[TabId(1), TabId(2)]);
    }
    /// A Save As that reserves the chosen path while its check was in
    /// flight still refuses it: the picker stays open and says why.
    #[test]
    fn reservation_made_while_the_check_ran_refuses_the_reply() {
        let mut app = AppState::new();
        app.screen.loading = false;
        let path = PathBuf::from("/tmp/pending-save");
        let mut dialog = picker::Dialog::new(PathBuf::from("/tmp"), picker::Mode::Open);
        dialog.field.text = "pending-save".into();
        app.modal = Some(Modal::Open(Box::new(dialog)));
        app.focus = Some(Control::PathField);
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        let Some(Intent::Picker(request)) = app.request_picker(picker::Operation::Activate(
            path.clone(),
            picker::Mode::Open,
        )) else {
            panic!("the path is checked first");
        };
        app.screen.reserved_paths = vec![Arc::from(path.as_path())].into();
        app.picker_reply(picker::Reply {
            generation: request.generation,
            result: Ok(picker::Outcome::File(path.clone())),
        });
        assert!(app.finish_picker(&layout).is_none());
        assert!(
            matches!(&app.modal, Some(Modal::Open(dialog)) if dialog.field.text == "pending-save")
        );
        assert!(
            app.field_error
                .as_deref()
                .is_some_and(|error| error.contains("busy with Save As")),
            "{:?}",
            app.field_error
        );

        app.screen.reserved_paths = Arc::default();
        let Some(Intent::Picker(request)) = app.request_picker(picker::Operation::Activate(
            path.clone(),
            picker::Mode::Open,
        )) else {
            panic!("the path is checked again");
        };
        app.picker_reply(picker::Reply {
            generation: request.generation,
            result: Ok(picker::Outcome::File(path.clone())),
        });
        assert!(matches!(
            app.finish_picker(&layout),
            Some(Intent::Editor(Action::Open(opened))) if opened == path
        ));
    }
    /// The picker list moves its highlight by a row, a page or three rows
    /// per wheel step, stops at its ends, and asks for the next listing page
    /// only when paging past the last row.
    #[test]
    fn picker_list_moves_by_rows_pages_and_wheel() {
        let mut app = AppState::new();
        app.screen.loading = false;
        app.open_picker(picker::Mode::Open, None, None);
        let names: Vec<String> = (0..30).map(|i| format!("{i:02}.txt")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let Some(Modal::Open(dialog)) = &mut app.modal else {
            panic!("picker");
        };
        let mut page = picker::Page::files("/tmp/project".into(), &names);
        page.next = true;
        dialog.accept(page, true);
        app.focus = Some(Control::PickerList);
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        let rows = layout.list_rows() as usize;
        assert!(rows > 3, "several rows are visible");
        let highlight = |app: &AppState| match &app.modal {
            Some(Modal::Open(dialog)) => dialog.highlight,
            _ => panic!("picker closed"),
        };
        let step = |app: &mut AppState, movement| {
            app.command(Command::Move(movement, false), &layout);
            highlight(app)
        };
        assert_eq!(step(&mut app, Movement::Down), 1);
        assert_eq!(step(&mut app, Movement::PageDown), 1 + rows);
        assert_eq!(step(&mut app, Movement::Up), rows);
        assert_eq!(step(&mut app, Movement::PageUp), 0);
        assert_eq!(step(&mut app, Movement::Up), 0, "stops at the top");
        assert_eq!(step(&mut app, Movement::PageUp), 0);
        let wheel = |app: &mut AppState, kind| {
            let area = layout.target_area(Control::PickerList).unwrap();
            app.input(
                Input::Pointer(MouseEvent {
                    kind,
                    column: area.x + 1,
                    row: area.y + 1,
                    modifiers: KeyModifiers::NONE,
                }),
                &layout,
            );
            highlight(app)
        };
        assert_eq!(wheel(&mut app, MouseEventKind::ScrollDown), 3);
        assert_eq!(wheel(&mut app, MouseEventKind::ScrollUp), 0);
        // Down stops at the last row; PageDown there asks for the next page.
        let browses = |intent: Option<Intent>| {
            matches!(
                intent,
                Some(Intent::Picker(picker::Request {
                    operation: picker::Operation::Browse { .. },
                    ..
                }))
            )
        };
        if let Some(Modal::Open(dialog)) = &mut app.modal {
            dialog.highlight = 28;
        }
        let intent = app.command(Command::Move(Movement::PageDown, false), &layout);
        assert!(!browses(intent), "the last row is reached first");
        assert_eq!(highlight(&app), 29);
        let intent = app.command(Command::Move(Movement::Down, false), &layout);
        assert!(!browses(intent), "Down never pages");
        assert_eq!(highlight(&app), 29);
        assert!(matches!(
            app.command(Command::Move(Movement::PageDown, false), &layout),
            Some(Intent::Picker(picker::Request {
                operation: picker::Operation::Browse { .. },
                ..
            }))
        ));
    }
}
