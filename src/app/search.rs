//! Search window focus, literal fields, and paged occurrence navigation.
use super::*;
use crate::{
    editor::search::{
        Operation, SearchRequest,
        folder::Scope,
        results::{PAGE_SIZE, PageRequest, Rows},
    },
    search::Query,
};
use unicode_segmentation::UnicodeSegmentation;

pub(crate) const SUBMIT: u8 = 17;
pub(crate) const OPTIONS: u8 = 18;
pub(crate) const SHOW_RESULTS: u8 = 19;
pub(crate) const FORM_UP: u8 = 20;
pub(crate) const FORM_DOWN: u8 = 21;
pub(crate) const CLOSE: u8 = 10;
pub(crate) const MINIMIZE: u8 = 22;
pub(crate) const RESTORE: u8 = 23;
const EXPANDED_OPTIONS: [u8; 6] = [2, 3, 11, 12, 13, 4];

/// Bounded session fields and the visible slice of keyboard/mouse controls.
#[derive(Default)]
pub(crate) struct Panel {
    pub open: bool,
    pub minimized: bool,
    pub replace: bool,
    pub query: Query,
    pub replacement: String,
    pub all: bool,
    pub row: usize,
    pub field: u8,
    pub expanded: bool,
    pub list_open: bool,
    pub result_top: u64,
    pub result_focus: Option<u64>,
    visible_results: u16,
    hidden: Option<u64>,
    /// The passive page last asked for: generation, first row, and the
    /// result count then. Rows from unopened files follow the tabs' rows in
    /// the same generation, so a larger count asks again.
    requested: Option<(u64, u64, u64)>,
    expected: Option<(u64, u64)>,
    pub(super) focus_after_find: Option<u64>,
    restore_focus: Option<Control>,
    cursor: [Option<usize>; 2],
    /// The last Replace All count token handed to the editor.
    count_token: u64,
}

impl Panel {
    /// Visible form rows before clipping to the available height.
    pub(crate) fn groups(&self, busy: bool) -> Vec<Vec<u8>> {
        let mut groups = vec![vec![0, SUBMIT]];
        if self.replace {
            groups.extend([vec![1], vec![7, 8]]);
        }
        groups.push(vec![OPTIONS]);
        if self.expanded {
            groups.extend([vec![2, 3], vec![11, 12, 13], vec![4]]);
        }
        groups.push(vec![5, 6, 14]);
        if busy {
            groups.push(vec![9]);
        }
        groups
    }

    pub(crate) fn controls(&self, busy: bool) -> Vec<u8> {
        let mut controls: Vec<_> = self.groups(busy).into_iter().flatten().collect();
        if self.replace {
            // Tab between the text fields without visiting the equivalent Find action.
            controls.swap(1, 2);
        }
        controls
    }

    pub(crate) fn current_rows<'a>(&self, rows: &'a Rows) -> Option<&'a Rows> {
        (self.hidden != Some(rows.generation)).then_some(rows)
    }

    pub(crate) fn result_offset(&self, rows: &Rows, capacity: u16) -> u64 {
        self.result_top
            .min(rows.count.saturating_sub(u64::from(capacity.max(1))))
    }

    pub(crate) fn field_cursor(&self, field: u8, text: &str) -> usize {
        text.floor_char_boundary(
            self.cursor[usize::from(field)]
                .unwrap_or(text.len())
                .min(text.len()),
        )
    }

    pub(super) fn move_field(&mut self, field: u8, movement: Movement) {
        let text = if field == 0 {
            &self.query.literal
        } else {
            &self.replacement
        };
        let offset = self.field_cursor(field, text);
        let next = match movement {
            Movement::Left => text[..offset]
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(start, _)| start),
            Movement::Right => offset + text[offset..].graphemes(true).next().map_or(0, str::len),
            Movement::Home | Movement::Start => 0,
            Movement::End | Movement::Finish => text.len(),
            _ => return,
        };
        self.set_field_cursor(field, next);
    }

    pub(super) fn set_field_cursor(&mut self, field: u8, offset: usize) {
        self.cursor[usize::from(field)] = Some(offset);
    }

    pub(crate) fn request(&self, operation: Operation) -> SearchRequest {
        SearchRequest {
            replacement_scope: None,
            navigation: None,
            query: self.query.clone(),
            replacement: self.replacement.clone(),
            all: self.all,
            operation,
            browse: self.open,
            expected: self.expected,
            folder: None,
            count: None,
        }
    }
    pub(crate) fn label(&self, index: u8) -> String {
        match index {
            0 => format!("Find: {}", display(&self.query.literal)),
            1 => format!("Replace: {}", display(&self.replacement)),
            2 => format!(
                "{} Match case",
                if self.query.match_case { "[x]" } else { "[ ]" }
            ),
            3 => format!(
                "{} Match Whole Word",
                if self.query.whole_word { "[x]" } else { "[ ]" }
            ),
            4 => self.scope_label().into(),
            5 => "Previous".into(),
            6 => "Next".into(),
            7 => "Replace Next".into(),
            8 | 15 => "Replace All".into(),
            9 => "Cancel search".into(),
            CLOSE => "×".into(),
            11 => "Tab".into(),
            12 => "LF".into(),
            13 => "CRLF".into(),
            14 => "Summary".into(),
            SUBMIT => "Find".into(),
            OPTIONS if self.expanded => "⌄ Options".into(),
            OPTIONS => format!(
                "› Options  Case {} · Match Whole Word {} · {}",
                if self.query.match_case { "on" } else { "off" },
                if self.query.whole_word { "on" } else { "off" },
                self.scope_label()
            ),
            SHOW_RESULTS if self.list_open => "Form".into(),
            SHOW_RESULTS => "List".into(),
            FORM_UP => "↑".into(),
            FORM_DOWN => "↓".into(),
            MINIMIZE => "−".into(),
            RESTORE => "+".into(),
            _ => "Cancel".into(),
        }
    }

    pub(crate) fn scope_label(&self) -> &'static str {
        if self.all {
            "Current session"
        } else {
            "Current tab"
        }
    }
}
/// Escape actual controls distinctly from literal backslashes; never emit terminal bytes.
pub(crate) fn display(text: &str) -> String {
    let mut result = String::new();
    for ch in text.chars() {
        if ch == '\\' || ch.is_control() || crate::text::is_bidi_format(ch) {
            result.extend(ch.escape_default());
        } else {
            result.push(ch);
        }
    }
    result
}

impl AppState {
    /// A search request for the window's fields. In a folder session it
    /// carries the folder, so Current session also searches unopened files.
    pub(crate) fn search_request(&self, operation: Operation) -> SearchRequest {
        SearchRequest {
            folder: self.folder.as_ref().map(|panel| Scope {
                root: panel.root.clone(),
                show_hidden: panel.tree.show_hidden(),
                server: panel.server().cloned(),
            }),
            ..self.search.request(operation)
        }
    }

    /// Whether the Replace All confirmation may be accepted: a request
    /// that needed a count has a complete one.
    pub(crate) fn replace_all_ready(&self, request: &SearchRequest) -> bool {
        request.count.is_none_or(|token| {
            self.screen
                .search
                .counted
                .is_some_and(|(counted, counts)| counted == token && counts.complete)
        })
    }

    /// Scroll the wrapped report by one row, one viewport, or to an endpoint.
    pub(super) fn move_search_details(&mut self, movement: Movement, layout: &LayoutSnapshot) {
        let page = layout
            .overlay
            .map_or(1, |area| area.height.saturating_sub(3).max(1)) as i16;
        let step = match movement {
            Movement::Up => -1,
            Movement::Down => 1,
            Movement::PageUp => -page,
            Movement::PageDown => page,
            Movement::Home | Movement::Start => {
                self.help_scroll = 0;
                self.dirty = true;
                return;
            }
            Movement::End | Movement::Finish => {
                self.help_scroll = layout.search_details_scroll_limit;
                self.dirty = true;
                return;
            }
            _ => return,
        };
        self.scroll_search_details(step, layout);
    }

    /// Scroll the Replace All confirmation text within `0..=dialog_scroll_limit`:
    /// Home and Ctrl+Home go to the top, End and Ctrl+End to the last page.
    fn move_replace_all_text(&mut self, movement: Movement, layout: &LayoutSnapshot) {
        let limit = layout.dialog_scroll_limit;
        let page = layout
            .overlay
            .map_or(1, |overlay| overlay.height.saturating_sub(3).max(1));
        self.help_scroll = match movement {
            Movement::Home | Movement::Start => 0,
            Movement::End | Movement::Finish => limit,
            Movement::Up => self.help_scroll.saturating_sub(1),
            Movement::PageUp => self.help_scroll.saturating_sub(page),
            Movement::Down => self.help_scroll.saturating_add(1),
            Movement::PageDown => self.help_scroll.saturating_add(page),
            Movement::Left | Movement::Right => self.help_scroll,
        }
        .min(limit);
        self.dirty = true;
    }

    pub(super) fn scroll_search_details(&mut self, delta: i16, layout: &LayoutSnapshot) {
        self.help_scroll = self
            .help_scroll
            .saturating_add_signed(delta)
            .min(layout.search_details_scroll_limit);
        self.dirty = true;
    }

    /// Retire the window before returning focus to the editor.
    pub(crate) fn close_search(&mut self) {
        self.search.minimized = false;
        self.search.restore_focus = None;
        self.search.hidden = Some(self.screen.search.rows.generation);
        self.leave_search_window();
    }

    /// Keep the query and results while handing the terminal back to the editor.
    pub(crate) fn minimize_search(&mut self) {
        self.search.restore_focus = self.focus;
        self.search.minimized = true;
        self.leave_search_window();
    }

    /// Reopen the same panel without submitting work or replaying navigation.
    pub(super) fn restore_search(&mut self) {
        self.search.minimized = false;
        self.search.open = true;
        let have_results = self
            .search
            .current_rows(&self.screen.search.rows)
            .is_some_and(|rows| rows.count != 0);
        match self.search.restore_focus.take() {
            Some(Control::SearchList | Control::SearchResult(_)) if have_results => {
                self.focus = Some(Control::SearchList);
            }
            Some(Control::Search(index))
                if self
                    .search
                    .controls(self.screen.search.busy)
                    .contains(&index) =>
            {
                self.search_focus(index);
            }
            _ => self.search_focus(0),
        }
        self.capture = None;
        self.dirty = true;
    }

    fn leave_search_window(&mut self) {
        self.revoke_native_clipboard();
        self.search.open = false;
        self.search.focus_after_find = None;
        self.field_generation = self.field_generation.wrapping_add(1);
        self.field_paste = None;
        self.field_submit = None;
        self.search_submit_field = None;
        self.focus = Some(Control::Content);
        self.capture = None;
        self.dirty = true;
    }

    pub(super) fn search_field_changed(&mut self) -> Intent {
        if self.search.field == 1 {
            Intent::Editor(Action::InvalidateReplacement)
        } else {
            self.invalidate_search_rows()
        }
    }

    pub(super) fn invalidate_search_rows(&mut self) -> Intent {
        self.search.focus_after_find = None;
        self.search.hidden = Some(self.screen.search.rows.generation);
        self.search.result_top = 0;
        self.search.result_focus = None;
        self.search.requested = None;
        self.search.expected = None;
        Intent::Editor(Action::InvalidateSearch)
    }

    /// A completed Find can transfer focus only for its own accepted submission.
    pub(crate) fn expect_find_focus(&mut self, sequence: u64) {
        self.search.focus_after_find = Some(sequence);
    }

    pub(super) fn sync_find_focus(&mut self) {
        let status = &self.screen.search;
        if let Some(sequence) = self.search.focus_after_find
            && status.find_submission == Some(sequence)
        {
            if self.search.open
                && self.modal.is_none()
                && !self.help
                && matches!(self.focus, Some(Control::Search(0 | SUBMIT)))
                && status.current.is_some()
                && status.rows.live != 0
            {
                if status.rows.current.is_some() {
                    self.list_focus();
                    return;
                }
                if status.rows.page.is_empty() && status.rows.error.is_none() {
                    return;
                }
            }
            self.search.focus_after_find = None;
        }
    }

    pub(super) fn sync_search_selection(&mut self, rows: &Rows) {
        if self.search.expected.is_some_and(|(generation, index)| {
            generation == rows.generation
                && (rows.current == Some(index)
                    || index
                        .checked_sub(rows.start)
                        .and_then(|local| rows.page.get(local as usize))
                        .is_some_and(|row| row.change.is_some()))
        }) {
            self.search.expected = None;
        }
        if self.screen.search.rows.current != rows.current
            && let Some(row) = rows.current
        {
            self.search.result_focus = Some(row);
            self.search.result_top = row.saturating_sub(u64::from(self.search.visible_results > 1));
        }
    }

    /// Keep the selection visible when its viewport shrinks, even across a modal.
    pub(super) fn search_resize_results(&mut self, capacity: u16) {
        if capacity == 0 {
            return;
        }
        let previous = std::mem::replace(&mut self.search.visible_results, capacity);
        if previous > capacity
            && let Some(row) = self.search.result_focus
            && let Some(rows) = self.search.current_rows(&self.screen.search.rows)
        {
            let prior_top = self.search.result_offset(rows, previous);
            let top = self.search.result_offset(rows, capacity);
            let adjusted = top.clamp(row.saturating_sub(u64::from(capacity - 1)), row);
            if (prior_top..prior_top + u64::from(previous)).contains(&row) && adjusted != top {
                self.search.result_top = adjusted;
                self.dirty = true;
            }
        }
    }

    pub(super) fn search_fetch(&mut self, layout: &LayoutSnapshot) -> Option<Intent> {
        // Compact form view has no result cells until the first row is identified.
        let waiting_for_selection = layout.search_bounds().is_some()
            && self.search.focus_after_find.is_some()
            && self.search.focus_after_find == self.screen.search.find_submission;
        let capacity = layout
            .search_result_rows()
            .max(u16::from(waiting_for_selection));
        let rows = self.search.current_rows(&self.screen.search.rows)?;
        if capacity == 0 || rows.count == 0 {
            return None;
        }
        let start = self.search.result_offset(rows, capacity);
        let end = (start + u64::from(capacity)).min(rows.count);
        if start >= rows.start && end <= rows.start + rows.page.len() as u64
            || self.search.requested == Some((rows.generation, start, rows.count))
        {
            return None;
        }
        let generation = rows.generation;
        self.search.requested = Some((generation, start, rows.count));
        Some(Intent::Editor(Action::SearchPage(PageRequest {
            generation,
            start,
            jump: None,
            navigation: None,
        })))
    }

    /// Allow a passive page request to be retried if the editor queue rejected it.
    pub(crate) fn search_page_rejected(&mut self, request: PageRequest) {
        if request.jump.is_none()
            && self.search.requested.is_some_and(|(generation, start, _)| {
                (generation, start) == (request.generation, request.start)
            })
        {
            self.search.requested = None;
        }
    }

    pub(super) fn search_wheel(&mut self, up: bool, layout: &LayoutSnapshot, over_list: bool) {
        if over_list {
            let rows = &self.screen.search.rows;
            let capacity = layout.search_result_rows();
            let step = i64::from(capacity.min(3));
            self.search.result_top = self
                .search
                .result_offset(rows, capacity)
                .saturating_add_signed(if up { -step } else { step })
                .min(rows.count.saturating_sub(u64::from(capacity)));
        } else {
            self.search_form_step(!up);
        }
        self.dirty = true;
    }
    pub(super) fn search_field_focused(&self) -> bool {
        self.search.open
            && self.modal.is_none()
            && !self.help
            && matches!(self.focus, Some(Control::Search(0 | 1)))
    }
    pub(super) fn search_focus(&mut self, index: u8) {
        self.search.focus_after_find = None;
        if index <= 1 {
            self.search.field = index;
        }
        if let Some(row) = self
            .search
            .groups(self.screen.search.busy)
            .iter()
            .position(|group| group.contains(&index))
        {
            self.search.row = row;
            self.search.list_open = false;
        }
        self.focus = Some(Control::Search(index));
        self.dirty = true;
    }

    fn search_form_step(&mut self, down: bool) {
        let groups = self.search.groups(self.screen.search.busy);
        let row = self
            .search
            .row
            .saturating_add_signed(if down { 1 } else { -1 })
            .min(groups.len() - 1);
        self.search_focus(groups[row][0]);
    }

    fn list_focus(&mut self) {
        self.search.focus_after_find = None;
        self.search.list_open = true;
        let rows = &self.screen.search.rows;
        let selected = rows.current.unwrap_or(0);
        let visible = self.search.visible_results.max(1);
        let top = self.search.result_offset(rows, visible);
        if selected < top || selected >= top + u64::from(visible) {
            self.search.result_top = selected;
        }
        self.search.result_focus = Some(selected);
        self.focus = Some(Control::SearchList);
        self.dirty = true;
    }

    fn search_select(&mut self, row: u64, layout: &LayoutSnapshot) -> Option<Intent> {
        self.search.focus_after_find = None;
        let rows = self.search.current_rows(&self.screen.search.rows)?;
        if row >= rows.count {
            return None;
        }
        let capacity = u64::from(layout.search_result_rows().max(1));
        let top = self.search.result_offset(rows, capacity as u16);
        self.search.result_top = row.clamp(top.min(row), top.max(row.saturating_sub(capacity - 1)));
        self.search.result_top = self
            .search
            .result_top
            .min(rows.count.saturating_sub(capacity));
        self.search.result_focus = Some(row);
        self.search.list_open = true;
        self.focus = Some(Control::SearchList);
        self.dirty = true;
        let generation = rows.generation;
        let start = self.search.result_top.min(row);
        self.search.requested = Some((generation, start, rows.count));
        self.search.expected = Some((generation, row));
        Some(Intent::Editor(Action::SearchPage(PageRequest {
            generation,
            start: start.max(row.saturating_sub(PAGE_SIZE as u64 - 1)),
            jump: Some(row),
            navigation: None,
        })))
    }

    fn search_move(
        &mut self,
        control: Control,
        movement: Movement,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        self.search.focus_after_find = None;
        if matches!(control, Control::SearchList | Control::SearchResult(_)) {
            let count = self.screen.search.rows.count;
            let row = self
                .search
                .result_focus
                .or(self.screen.search.rows.current)
                .unwrap_or(0);
            if count == 0 {
                return None;
            }
            let step = i64::from(layout.search_result_rows().max(1));
            let next = match movement {
                Movement::Up => row.saturating_sub(1),
                Movement::Down => row.saturating_add(1),
                Movement::PageUp => row.saturating_add_signed(-step),
                Movement::PageDown => row.saturating_add_signed(step),
                Movement::Home | Movement::Start => 0,
                Movement::End | Movement::Finish => count - 1,
                _ => return None,
            }
            .min(count - 1);
            return (next != row)
                .then(|| self.search_select(next, layout))
                .flatten();
        }
        let Control::Search(index) = control else {
            return None;
        };
        if matches!(index, MINIMIZE | CLOSE) {
            match movement {
                Movement::Left => self.search_focus(MINIMIZE),
                Movement::Right => self.search_focus(CLOSE),
                Movement::Down => self.search_focus(0),
                _ => {}
            }
            return None;
        }
        let groups = self.search.groups(self.screen.search.busy);
        let Some(row) = groups.iter().position(|group| group.contains(&index)) else {
            self.search_focus(0);
            return None;
        };
        match movement {
            Movement::Down | Movement::Up => {
                let down = movement == Movement::Down;
                let step = if down { 1 } else { -1 };
                if let Some(next) = EXPANDED_OPTIONS
                    .iter()
                    .position(|&option| index == option)
                    .and_then(|option| option.checked_add_signed(step))
                    .and_then(|option| EXPANDED_OPTIONS.get(option))
                {
                    self.search_focus(*next);
                } else if let Some(target) =
                    row.checked_add_signed(step).and_then(|row| groups.get(row))
                {
                    self.search_focus(target[0]);
                } else if !down && row == 0 {
                    self.search_focus(MINIMIZE);
                }
            }
            Movement::Left | Movement::Right if index == OPTIONS => {
                self.search.expanded = movement == Movement::Right;
                self.dirty = true;
            }
            Movement::Right
                if index == 0
                    && self.field_paste.is_none()
                    && self.search.field_cursor(0, &self.search.query.literal)
                        == self.search.query.literal.len() =>
            {
                self.search_focus(SUBMIT);
            }
            Movement::Left
            | Movement::Right
            | Movement::Home
            | Movement::End
            | Movement::Start
            | Movement::Finish
                if index <= 1 =>
            {
                if self.field_paste.is_none() {
                    self.search.move_field(index, movement);
                    self.dirty = true;
                }
            }
            Movement::Left | Movement::Right => {
                let group = &groups[row];
                let cell = group.iter().position(|&item| item == index).unwrap_or(0);
                let next = cell
                    .saturating_add_signed(if movement == Movement::Right { 1 } else { -1 })
                    .min(group.len() - 1);
                self.search_focus(group[next]);
            }
            _ => {}
        }
        None
    }
    /// Some(None) means handled without a runtime effect; None permits normal routing.
    pub(super) fn search_command(
        &mut self,
        command: Command,
        layout: &LayoutSnapshot,
    ) -> Option<Option<Intent>> {
        if let Some(Modal::ReplaceAll(_)) = &self.modal {
            return Some(match command {
                Command::Cancel => {
                    self.modal = None;
                    self.focus = Some(Control::Search(8));
                    self.dirty = true;
                    None
                }
                Command::FocusNext
                | Command::FocusPrevious
                | Command::PreviousControl
                | Command::Tab => {
                    self.focus = layout.next(
                        self.focus,
                        matches!(command, Command::FocusPrevious | Command::PreviousControl),
                    );
                    self.dirty = true;
                    None
                }
                Command::Move(movement @ (Movement::Left | Movement::Right), _) => {
                    self.focus = Some(Control::Search(if movement == Movement::Left {
                        15
                    } else {
                        16
                    }));
                    self.dirty = true;
                    None
                }
                Command::Move(movement, _) => {
                    self.move_replace_all_text(movement, layout);
                    None
                }
                Command::Activate | Command::Newline
                    if layout.area.width >= 40 && layout.area.height >= 8 =>
                {
                    if self.focus == Some(Control::Search(15)) {
                        if let Some(Modal::ReplaceAll(request)) = &self.modal
                            && !self.replace_all_ready(request)
                        {
                            self.dirty = true;
                            return Some(None);
                        }
                        let Some(Modal::ReplaceAll(mut request)) = self.modal.take() else {
                            unreachable!()
                        };
                        request.count = None;
                        self.focus = Some(Control::Search(8));
                        self.dirty = true;
                        Some(Intent::Editor(Action::Search(request)))
                    } else {
                        self.modal = None;
                        self.focus = Some(Control::Search(8));
                        self.dirty = true;
                        None
                    }
                }
                _ => None,
            });
        }
        if self.modal.is_some() || self.help || self.guard_request.is_some() {
            return None;
        }
        if matches!(command, Command::Find | Command::Replace) {
            if self.is_held_up(command) {
                self.say_held_up();
                return Some(None);
            }
            if self.search.minimized {
                self.restore_search();
                return Some(None);
            }
            if !self.search.open {
                self.search.expanded = false;
                self.search.result_top = 0;
                self.search.result_focus = None;
                self.search.visible_results = 0;
                self.search.requested = None;
                self.search.expected = None;
            }
            self.search.open = true;
            self.search.replace = command == Command::Replace;
            self.search.row = 0;
            self.field_generation = self.field_generation.wrapping_add(1);
            self.field_error = None;
            self.search_focus(0);
            return Some(Some(Intent::Editor(Action::RevokeSearch)));
        }
        if matches!(
            command,
            Command::FindNext
                | Command::FindPrevious
                | Command::ReplaceNext
                | Command::ReplaceAll
                | Command::CancelSearch
        ) {
            if !self.search.open || !matches!(self.key_context(), Context::Search) {
                return Some(None);
            }
            self.search.focus_after_find = None;
            if command == Command::CancelSearch {
                return Some(Some(Intent::Editor(Action::CancelSearch)));
            }
            if self.search.query.literal.is_empty() {
                return Some(None);
            }
            if matches!(command, Command::ReplaceNext | Command::ReplaceAll) && !self.search.replace
            {
                return self.search_command(Command::Replace, layout);
            }
            let operation = match command {
                Command::FindPrevious => Operation::Previous,
                Command::ReplaceNext => Operation::ReplaceNext,
                Command::ReplaceAll => Operation::ReplaceAll,
                _ => Operation::Next,
            };
            if operation == Operation::ReplaceNext
                && let Some((generation, row)) = self.search.expected
                && (self.screen.search.rows.generation != generation
                    || self.screen.search.rows.current != Some(row))
            {
                self.field_message(if self.screen.search.rows.generation == generation {
                    "Wait for the selected match to be revealed"
                } else {
                    "Results changed; select a match again"
                });
                return Some(None);
            }
            if matches!(operation, Operation::Next | Operation::Previous) {
                self.search.expected = None;
            }
            self.field_error = None;
            let mut request = self.search_request(operation);
            if matches!(operation, Operation::ReplaceNext | Operation::ReplaceAll)
                && !self.search.all
                && !self.screen.can_replace
            {
                self.field_message("Replacement unavailable for read-only retained history");
                return Some(None);
            }
            if operation == Operation::ReplaceAll {
                // Current session in a folder session counts first, so the
                // confirmation can say how many tabs and files will change.
                let counting = request.all && request.folder.is_some();
                if counting {
                    self.search.count_token = self.search.count_token.wrapping_add(1);
                    request.count = Some(self.search.count_token);
                }
                self.modal = Some(Modal::ReplaceAll(request.clone()));
                self.focus = Some(Control::Search(16));
                self.dirty = true;
                if counting {
                    request.operation = Operation::List;
                    return Some(Some(Intent::Editor(Action::Search(request))));
                }
                return Some(Some(Intent::Editor(Action::RevokeSearch)));
            }
            return Some(Some(Intent::Editor(Action::Search(request))));
        }
        if !self.search.open {
            return None;
        }
        if command == Command::Cancel {
            self.search.focus_after_find = None;
            if self.screen.search.busy {
                return Some(Some(Intent::Editor(Action::CancelSearch)));
            }
            return Some(Some(Intent::DismissSearch));
        }
        if command == Command::FocusEditor
            && matches!(
                self.focus,
                Some(Control::Search(_) | Control::SearchList | Control::SearchResult(_))
            )
        {
            self.search.focus_after_find = None;
            self.focus = Some(Control::Content);
            self.dirty = true;
            return Some(None);
        }
        if command == Command::FocusSearch && self.focus == Some(Control::Content) {
            self.search_focus(self.search.field);
            return Some(None);
        }
        let Some(focus @ (Control::Search(_) | Control::SearchList | Control::SearchResult(_))) =
            self.focus
        else {
            return None;
        };
        let direct = match command {
            Command::ToggleMatchCase => Some(2),
            Command::ToggleWholeWord => Some(3),
            Command::ToggleSearchScope => Some(4),
            Command::CloseSearch => Some(CLOSE),
            Command::InsertQueryTab => Some(11),
            Command::InsertQueryLf => Some(12),
            Command::InsertQueryCrlf => Some(13),
            Command::SearchDetails => Some(14),
            _ => None,
        };
        let focus = direct.map_or(focus, Control::Search);
        if let Command::Move(movement, _) = command {
            return Some(self.search_move(focus, movement, layout));
        }
        if !matches!(focus, Control::Search(_)) {
            return match command {
                Command::Activate | Command::Newline if layout.contains(focus) => {
                    let row = match focus {
                        Control::SearchResult(row) => Some(row),
                        _ => self.search.result_focus,
                    };
                    Some(row.and_then(|row| self.search_select(row, layout)))
                }
                Command::Tab | Command::PreviousControl => {
                    self.search_focus(0);
                    Some(None)
                }
                _ => None,
            };
        }
        let Control::Search(index) = focus else {
            unreachable!()
        };
        if matches!(command, Command::Tab | Command::PreviousControl) {
            if self.field_paste.is_some() {
                self.field_message("Wait for field paste before changing controls");
                return Some(None);
            }
            if self
                .search
                .current_rows(&self.screen.search.rows)
                .is_some_and(|rows| rows.count != 0)
            {
                self.list_focus();
                return Some(None);
            }
            let controls = self.search.controls(self.screen.search.busy);
            let current = controls.iter().position(|i| *i == index).unwrap_or(0);
            self.search_focus(
                controls[(current
                    + if command == Command::PreviousControl {
                        controls.len() - 1
                    } else {
                        1
                    })
                    % controls.len()],
            );
            return Some(None);
        }
        if command == Command::Backspace && index <= 1 {
            self.edit_field(FieldEdit::Backspace);
            return Some(Some(self.search_field_changed()));
        }
        if direct.is_none() && !matches!(command, Command::Activate | Command::Newline) {
            return None;
        }
        if layout.area.width < 40 || layout.area.height < 8 {
            return Some(None);
        }
        let target = direct.unwrap_or(index);
        if matches!(target, MINIMIZE | CLOSE) && layout.contains(Control::Search(target)) {
            return Some(Some(if target == MINIMIZE {
                Intent::MinimizeSearch
            } else {
                Intent::DismissSearch
            }));
        }
        if let Some(pending) = &mut self.field_paste {
            if direct.is_none() {
                pending.submit = true;
                self.search_submit_field = Some(self.search.field);
            }
            return Some(None);
        }
        let index = target;
        if direct.is_none() && !layout.contains(Control::Search(index)) && !matches!(index, 0 | 1) {
            return Some(None);
        }
        if self.search.query.literal.is_empty() && matches!(index, 0 | 1 | 5..=8 | SUBMIT) {
            return Some(None);
        }
        Some(match index {
            0 | SUBMIT => {
                self.search.focus_after_find = None;
                self.search.expected = None;
                self.field_error = None;
                Some(Intent::Editor(Action::Search(
                    self.search_request(Operation::First),
                )))
            }
            1 | 7 => self.search_command(Command::ReplaceNext, layout).flatten(),
            2 => {
                self.search.query.match_case = !self.search.query.match_case;
                self.dirty = true;
                Some(self.invalidate_search_rows())
            }
            3 => {
                self.search.query.whole_word = !self.search.query.whole_word;
                self.dirty = true;
                Some(self.invalidate_search_rows())
            }
            4 => {
                self.search.all = !self.search.all;
                self.dirty = true;
                Some(self.invalidate_search_rows())
            }
            5 => self.search_command(Command::FindPrevious, layout).flatten(),
            6 => self.search_command(Command::FindNext, layout).flatten(),
            8 => self.search_command(Command::ReplaceAll, layout).flatten(),
            9 => Some(Intent::Editor(Action::CancelSearch)),
            11..=13 => {
                let field = self.search.field;
                self.search_focus(field);
                self.edit_field(FieldEdit::Text(
                    match index {
                        11 => "\t",
                        12 => "\n",
                        _ => "\r\n",
                    }
                    .into(),
                ));
                Some(self.search_field_changed())
            }
            14 => {
                self.opener = self.focus;
                self.modal = Some(Modal::SearchDetails(
                    self.screen.search.summary(&self.screen.tabs),
                ));
                self.focus = Some(Control::DetailsClose);
                self.help_scroll = 0;
                self.dirty = true;
                Some(Intent::Editor(Action::RevokeSearch))
            }
            OPTIONS => {
                self.search.expanded = !self.search.expanded;
                self.search_focus(OPTIONS);
                None
            }
            SHOW_RESULTS => {
                if self.search.list_open {
                    let groups = self.search.groups(self.screen.search.busy);
                    self.search_focus(groups[self.search.row.min(groups.len() - 1)][0]);
                } else {
                    self.list_focus();
                }
                None
            }
            FORM_UP | FORM_DOWN => {
                self.search_form_step(index == FORM_DOWN);
                None
            }
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    fn layout(app: &AppState) -> LayoutSnapshot {
        LayoutSnapshot::for_app(Rect::new(0, 0, 40, 8), app, 1)
    }

    /// Folders A9 (live): in a session search the tabs' rows come first and
    /// unopened files' rows follow in the same result generation. A page
    /// asked for while only the tabs' rows existed is asked for again once
    /// the count grows, and only once for each count.
    #[test]
    fn a_page_is_asked_for_again_when_the_result_count_grows() {
        let mut app = AppState::new();
        app.search.open = true;
        let area = Rect::new(0, 0, 80, 24);
        let rows = &mut Arc::make_mut(&mut app.screen.search).rows;
        rows.generation = 7;
        rows.count = 2;
        rows.live = 2;
        let geometry = LayoutSnapshot::for_app(area, &app, 1);
        let asked = |intent: Option<Intent>| match intent {
            Some(Intent::Editor(Action::SearchPage(request))) => Some(request.start),
            _ => None,
        };
        assert_eq!(asked(app.search_fetch(&geometry)), Some(0));
        assert_eq!(asked(app.search_fetch(&geometry)), None, "still pending");

        let rows = &mut Arc::make_mut(&mut app.screen.search).rows;
        rows.count = 5;
        rows.live = 5;
        let geometry = LayoutSnapshot::for_app(area, &app, 1);
        assert_eq!(asked(app.search_fetch(&geometry)), Some(0));
        assert_eq!(asked(app.search_fetch(&geometry)), None, "still pending");
    }

    /// In a folder session with no tabs, choosing an unopened file's row in
    /// the results list by keyboard opens the session's first tab. The
    /// focus stays in the search window, so the next arrow key moves to the
    /// next result instead of the editor's caret. A first tab that appears
    /// while the focus is elsewhere still takes it.
    #[test]
    fn the_first_tab_opened_from_the_results_list_leaves_focus_there() {
        let first_tab = |app: &mut AppState, focus: Option<Control>| {
            app.screen.tab = None;
            app.focus = focus;
            let mut screen = app.screen.clone();
            screen.tab = Some(crate::editor::TabId(1));
            app.update(screen, false);
            app.focus
        };
        let mut app = AppState::new();
        app.screen.loading = false;
        app.search.open = true;
        for focus in [
            Control::SearchList,
            Control::SearchResult(0),
            Control::Search(0),
        ] {
            assert_eq!(first_tab(&mut app, Some(focus)), Some(focus));
        }
        assert_eq!(
            first_tab(&mut app, Some(Control::FolderTree)),
            Some(Control::Content),
            "outside the search window the first tab takes the focus"
        );
        // A closed window cannot hold the focus, whatever it last was.
        app.search.open = false;
        assert_eq!(
            first_tab(&mut app, Some(Control::SearchList)),
            Some(Control::Content)
        );
    }

    #[test]
    fn field_paste_remains_bound_to_original_search_field() {
        let mut app = AppState::new();
        let mut geometry = layout(&app);
        app.command(Command::Replace, &geometry);
        geometry = layout(&app);
        app.input(Input::PasteStarted(Cancellation::default()), &geometry);
        app.command(Command::Tab, &geometry);
        app.input(Input::Text("replacement".into()), &geometry);
        let mut spool = crate::spool::Spool::temporary();
        spool.append(b"query").unwrap();
        app.input(Input::Paste(Arc::new(spool)), &geometry);
        app.event(Event::FieldPaste(app.field_generation, Ok("query".into())));
        assert_eq!(app.search.query.literal, "query");
        assert_eq!(app.search.replacement, "replacement");
    }

    #[test]
    fn reverse_field_focus_stays_inside_panel_and_f6_returns_to_editor() {
        let mut app = AppState::new();
        app.command(Command::Replace, &layout(&app));
        app.command(Command::Tab, &layout(&app));
        assert_eq!(app.focus, Some(Control::Search(1)));
        app.command(Command::PreviousControl, &layout(&app));
        assert_eq!(app.focus, Some(Control::Search(0)));
        app.command(Command::FocusEditor, &layout(&app));
        assert_eq!(app.focus, Some(Control::Content));
        app.command(Command::FocusSearch, &layout(&app));
        assert_eq!(app.focus, Some(Control::Search(0)));
    }

    #[test]
    fn search_command_remaps_require_expanded_search_focus() {
        let mut app = AppState::new();
        app.search.query.literal = "apple".into();
        for modifiers in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
            assert!(
                app.input(
                    Input::Key(KeyEvent::new(KeyCode::F(3), modifiers)),
                    &layout(&app)
                )
                .is_none()
            );
        }
        for command in [
            Command::FindNext,
            Command::FindPrevious,
            Command::ReplaceNext,
            Command::ReplaceAll,
            Command::CancelSearch,
        ] {
            assert!(app.command(command, &layout(&app)).is_none());
            assert!(!app.search.open);
        }
        app.command(Command::Find, &layout(&app));
        assert!(matches!(
            app.command(Command::FindNext, &layout(&app)),
            Some(Intent::Editor(Action::Search(_)))
        ));
        app.minimize_search();
        assert!(app.command(Command::FindPrevious, &layout(&app)).is_none());
        assert!(app.command(Command::CancelSearch, &layout(&app)).is_none());
        assert!(app.search.minimized);
    }

    #[test]
    fn oversize_and_invalid_search_pastes_preserve_previous_field() {
        let mut app = AppState::new();
        app.command(Command::Find, &layout(&app));
        app.input(Input::Text("keep".into()), &layout(&app));
        app.input(Input::Text("x".repeat(4096)), &layout(&app));
        assert_eq!(app.search.query.literal, "keep");
        app.input(Input::Text("\0".into()), &layout(&app));
        assert_eq!(app.search.query.literal, "keep");
        assert!(app.field_error.is_some());
    }

    #[test]
    fn every_control_is_keyboard_and_pointer_reachable_at_minimum_size() {
        let mut app = AppState::new();
        app.command(Command::Replace, &layout(&app));
        app.search.expanded = true;
        for index in app.search.controls(false) {
            assert_eq!(app.focus, Some(Control::Search(index)));
            let geometry = layout(&app);
            assert_eq!(geometry.content().height, 4);
            assert_eq!(geometry.search_bounds().unwrap().height, 3);
            let point = (0..8)
                .flat_map(|y| (0..40).map(move |x| (x, y)))
                .find(|(x, y)| geometry.hit(*x, *y) == Some(Control::Search(index)));
            assert!(
                point.is_some(),
                "control {index} has no visible pointer target"
            );
            app.command(Command::Tab, &geometry);
        }
        assert_eq!(app.focus, Some(Control::Search(0)));
        app.search.query.literal = "keep".into();
        let small = LayoutSnapshot::for_app(Rect::new(0, 0, 39, 7), &app, 2);
        app.command(Command::ReplaceAll, &small);
        assert_eq!(app.search.query.literal, "keep");
        app.focus = Some(Control::Search(15));
        assert!(app.command(Command::Activate, &small).is_none());
        assert!(matches!(app.modal, Some(Modal::ReplaceAll(_))));
        assert!(matches!(
            app.command(Command::Activate, &layout(&app)),
            Some(Intent::Editor(Action::Search(_)))
        ));
    }

    #[test]
    fn opening_path_clears_delayed_search_field_submission() {
        let mut app = AppState::new();
        app.search_submit_field = Some(1);
        app.open_picker(picker::Mode::Save, None, None);
        assert!(app.search_submit_field.is_none());
    }

    /// Replace Next replaces only the match the window shows as selected:
    /// while the selection is still being revealed, or after the results
    /// changed, it is refused with a reason. Read-only retained history
    /// refuses replacement.
    #[test]
    fn replace_next_refuses_a_changed_or_unrevealed_selection() {
        let mut app = AppState::new();
        app.command(Command::Replace, &layout(&app));
        app.search.query.literal = "a".into();
        app.screen.can_replace = true;
        let set_rows = |app: &mut AppState, generation, current| {
            let rows = &mut Arc::make_mut(&mut app.screen.search).rows;
            rows.generation = generation;
            rows.current = current;
        };
        app.search.expected = Some((5, 2));
        set_rows(&mut app, 5, Some(1));
        assert!(app.command(Command::ReplaceNext, &layout(&app)).is_none());
        assert_eq!(
            app.field_error.as_deref(),
            Some("Wait for the selected match to be revealed")
        );
        set_rows(&mut app, 6, Some(2));
        assert!(app.command(Command::ReplaceNext, &layout(&app)).is_none());
        assert_eq!(
            app.field_error.as_deref(),
            Some("Results changed; select a match again")
        );
        set_rows(&mut app, 5, Some(2));
        assert!(matches!(
            app.command(Command::ReplaceNext, &layout(&app)),
            Some(Intent::Editor(Action::Search(_)))
        ));
        assert!(app.field_error.is_none());
        // Find Next forgets the expected selection.
        set_rows(&mut app, 9, None);
        assert!(app.command(Command::FindNext, &layout(&app)).is_some());
        assert!(app.search.expected.is_none());

        app.screen.can_replace = false;
        for command in [Command::ReplaceNext, Command::ReplaceAll] {
            assert!(app.command(command, &layout(&app)).is_none());
            assert_eq!(
                app.field_error.as_deref(),
                Some("Replacement unavailable for read-only retained history")
            );
            assert!(app.modal.is_none());
        }
    }
    /// The query field's caret steps over whole graphemes; the Tab, LF and
    /// CRLF buttons insert at the caret; Find previous asks for the previous
    /// match and Cancel stops the search.
    #[test]
    fn search_field_caret_and_buttons() {
        let mut app = AppState::new();
        app.screen.loading = false;
        let area = Rect::new(0, 0, 100, 30);
        let geometry = |app: &AppState| LayoutSnapshot::for_app(area, app, 1);
        app.command(Command::Find, &geometry(&app));
        app.search.expanded = true;
        app.input(Input::Text("e\u{301}x🧑\u{200d}💻".into()), &geometry(&app));
        let accent = "e\u{301}".len();
        let text = app.search.query.literal.clone();
        let caret = |app: &AppState| app.search.field_cursor(0, &app.search.query.literal);
        let step = |app: &mut AppState, movement| {
            app.command(Command::Move(movement, false), &geometry(app));
            caret(app)
        };
        assert_eq!(caret(&app), text.len());
        assert_eq!(
            step(&mut app, Movement::Left),
            accent + 1,
            "emoji is one step"
        );
        assert_eq!(step(&mut app, Movement::Left), accent);
        assert_eq!(step(&mut app, Movement::Left), 0, "accented e is one step");
        assert_eq!(step(&mut app, Movement::Right), accent);
        assert_eq!(step(&mut app, Movement::End), text.len());
        assert_eq!(step(&mut app, Movement::Home), 0);
        assert_eq!(app.focus, Some(Control::Search(0)));

        // Each insert button types at the caret and leaves the focus in the field.
        for (button, inserted) in [(11, "\t"), (12, "\n"), (13, "\r\n")] {
            app.search.set_field_cursor(0, 0);
            app.focus = Some(Control::Search(button));
            assert!(
                geometry(&app).contains(Control::Search(button)),
                "button {button}"
            );
            app.command(Command::Activate, &geometry(&app));
            assert_eq!(app.search.query.literal, format!("{inserted}{text}"));
            assert_eq!(app.focus, Some(Control::Search(0)));
            assert_eq!(caret(&app), inserted.len());
            app.search.query.literal = text.clone();
        }

        app.focus = Some(Control::Search(5));
        match app.command(Command::Activate, &geometry(&app)) {
            Some(Intent::Editor(Action::Search(request))) => {
                assert!(matches!(request.operation, Operation::Previous));
            }
            other => panic!("Find previous: {other:?}"),
        }
        app.focus = Some(Control::Search(9));
        assert!(
            app.command(Command::Activate, &geometry(&app)).is_none(),
            "Cancel is hidden while idle"
        );
        Arc::make_mut(&mut app.screen.search).busy = true;
        assert!(geometry(&app).contains(Control::Search(9)));
        assert!(matches!(
            app.command(Command::Activate, &geometry(&app)),
            Some(Intent::Editor(Action::CancelSearch))
        ));
        app.focus = Some(Control::Search(0));
        assert!(matches!(
            app.command(Command::CancelSearch, &geometry(&app)),
            Some(Intent::Editor(Action::CancelSearch))
        ));
    }
    /// The results list pages by its visible height, stops at both ends and
    /// jumps home and to the end.
    #[test]
    fn result_list_pages_and_jumps_within_its_rows() {
        let mut app = AppState::new();
        app.screen.loading = false;
        let area = Rect::new(0, 0, 100, 30);
        app.command(Command::Find, &LayoutSnapshot::for_app(area, &app, 1));
        app.search.query.literal = "a".into();
        let rows = &mut Arc::make_mut(&mut app.screen.search).rows;
        rows.generation = 3;
        rows.count = 100;
        rows.live = 100;
        app.search.list_open = true;
        app.focus = Some(Control::SearchList);
        app.search.result_focus = Some(10);
        let geometry = LayoutSnapshot::for_app(area, &app, 1);
        let step = u64::from(geometry.search_result_rows());
        assert!(step > 1, "the list shows several rows");
        let press = |app: &mut AppState, movement| {
            let geometry = LayoutSnapshot::for_app(area, app, 1);
            app.command(Command::Move(movement, false), &geometry);
            app.search.result_focus
        };
        assert_eq!(press(&mut app, Movement::PageDown), Some(10 + step));
        assert_eq!(press(&mut app, Movement::PageUp), Some(10));
        assert_eq!(press(&mut app, Movement::End), Some(99));
        assert_eq!(
            press(&mut app, Movement::PageDown),
            Some(99),
            "stops at the end"
        );
        assert_eq!(press(&mut app, Movement::Up), Some(98));
        assert_eq!(press(&mut app, Movement::Home), Some(0));
        assert_eq!(press(&mut app, Movement::Down), Some(1));
        assert_eq!(
            press(&mut app, Movement::PageUp),
            Some(0),
            "stops at the top"
        );
        // Enter goes to the result, but not in a window too small to show it.
        for (area, goes) in [(area, true), (Rect::new(0, 0, 39, 7), false)] {
            let geometry = LayoutSnapshot::for_app(area, &app, 1);
            for command in [Command::Newline, Command::Activate] {
                let page = app.command(command, &geometry);
                let asked = matches!(page, Some(Intent::Editor(Action::SearchPage(_))));
                assert_eq!(asked, goes);
                assert_eq!(app.focus, Some(Control::SearchList));
            }
        }
    }
}
