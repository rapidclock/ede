//! The questions that `ssh` asks during a login, as dialogs.
//!
//! A question comes up over whatever is on the screen: a login can take a while,
//! and the user can have opened another dialog in the meantime. So the dialog is
//! a layer of its own above the editor and its [`Modal`](super::Modal), with its
//! own focus. It takes all input while it is open. What is under it stays as it
//! is and goes on afterwards.
//!
//! What the user types goes into the locked memory of the
//! [`Vault`](crate::ssh::secret::Vault), character by character, and from there
//! to the helper that `ssh` waits for. It is never in a string of ede's own.
//!
//! A question can close by itself while the user types the answer. The rest of that is
//! for nothing else then. The [reader](crate::ingress) of the terminal says for each key
//! and each paste which question it is for, also for a moment after that has closed.

use super::{
    AppState, Command, PasteTarget,
    save_all::{QUIET, can_be_typed},
};
use crate::{
    command::Movement,
    input::{Input, text},
    settings::Context,
    ssh::{
        ask::Class,
        connect::{Question, Remember, Reply},
        outcome::ChangedKey,
        secret::{Secret, Typing, wipe},
    },
    ui::{Control, LayoutSnapshot},
};
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// Lines of the text that the wheel moves.
const WHEEL_LINES: isize = 3;

/// A part of the dialog that takes keys and clicks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Spot {
    /// Where the answer is typed.
    Field,
    /// The box below it: remember a password, or show an answer.
    Tick,
    Button(Answer),
}

/// What a button of the dialog says.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Answer {
    Ok,
    Cancel,
    Accept,
    Yes,
    No,
}

impl Answer {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Cancel => "Cancel",
            Self::Accept => "Accept and Connect",
            Self::Yes => "Yes",
            Self::No => "No",
        }
    }
}

/// What a dialog is about.
#[derive(Debug)]
pub(crate) enum About {
    Question(Question),
    /// The login ended because the server's key changed.
    KeyChanged {
        /// The target.
        name: String,
        changed: ChangedKey,
    },
}

impl About {
    /// Whether the dialog is still of use. `ssh` can stop waiting.
    fn is_open(&self) -> bool {
        match self {
            Self::Question(question) => question.is_open(),
            Self::KeyChanged { .. } => true,
        }
    }

    /// What the field of the dialog is called, when it has one.
    pub(crate) fn field_label(&self) -> Option<&'static str> {
        let Self::Question(question) = self else {
            return None;
        };
        match question.class {
            Class::Password => Some("Password"),
            Class::Passphrase => Some("Passphrase"),
            Class::Other => Some("Answer"),
            Class::Notice | Class::Confirm | Class::NewServer => None,
        }
    }

    /// The text of the box, when the dialog has one.
    pub(crate) fn tick_label(&self) -> Option<&'static str> {
        let Self::Question(question) = self else {
            return None;
        };
        match (question.class, question.remember) {
            (Class::Password, Remember::Offered) => Some("Remember until ede closes"),
            (Class::Other, _) => Some("Show what I type"),
            _ => None,
        }
    }

    /// The buttons, and the one that the Escape key stands for. It has the
    /// focus at first when there is no field, so that a key that was meant for
    /// something else trusts nobody.
    pub(crate) fn buttons(&self) -> (&'static [Answer], Answer) {
        let Self::Question(question) = self else {
            return (&[Answer::Ok], Answer::Ok);
        };
        match question.class {
            Class::Password | Class::Passphrase | Class::Other => {
                (&[Answer::Ok, Answer::Cancel], Answer::Cancel)
            }
            Class::NewServer => (&[Answer::Accept, Answer::Cancel], Answer::Cancel),
            Class::Confirm => (&[Answer::Yes, Answer::No], Answer::No),
            Class::Notice => (&[Answer::Cancel], Answer::Cancel),
        }
    }
}

/// The dialog on the screen.
#[derive(Debug)]
pub(crate) struct Dialog {
    /// Tells it from the dialogs before and after it.
    pub(crate) id: u64,
    pub(crate) about: About,
    pub(crate) focus: Spot,
    /// The box is ticked.
    pub(crate) is_ticked: bool,
    /// The first line of the text that is shown.
    pub(crate) scroll: usize,
    /// Where the left button went down.
    press: Option<Spot>,
    since: Instant,
    /// It did not take a key or a paste that was meant for something else, and has said
    /// so.
    has_ignored: bool,
    /// Keeps a paste out of files, and tells what comes from the terminal for this
    /// dialog from what came for another one.
    typing: Option<Typing>,
}

impl Dialog {
    /// The number of its question for what comes from the terminal.
    fn question(&self) -> Option<u64> {
        self.typing.as_ref().map(Typing::question)
    }

    /// Where the answer is typed.
    pub(crate) fn field(&self) -> Option<&Secret> {
        match &self.about {
            About::Question(question) => question.field.as_ref(),
            About::KeyChanged { .. } => None,
        }
    }

    fn field_mut(&mut self) -> Option<&mut Secret> {
        match &mut self.about {
            About::Question(question) => question.field.as_mut(),
            About::KeyChanged { .. } => None,
        }
    }

    /// Whether the field shows what is in it.
    pub(crate) fn is_shown(&self) -> bool {
        matches!(&self.about, About::Question(question) if question.class == Class::Other)
            && self.is_ticked
    }

    /// The dialog closes without the user. They can be typing the answer, when there is
    /// one to type and they have seen that.
    fn leave(self, unseen: Duration) {
        if self.about.field_label().is_some()
            && self.since.elapsed() >= unseen
            && let Some(typing) = self.typing
        {
            typing.leave();
        }
    }

    /// End the dialog with this button.
    fn answer(self, answer: Answer) {
        let About::Question(mut question) = self.about else {
            return;
        };
        let remember = question.remember == Remember::Offered && self.is_ticked;
        let reply = match (answer, question.field.take()) {
            (Answer::Ok, Some(secret)) => Reply::Text(secret, remember),
            (Answer::Accept | Answer::Yes, _) => Reply::Yes,
            (Answer::No, _) => Reply::No,
            (Answer::Ok | Answer::Cancel, _) => Reply::Cancel,
        };
        question.answer(reply);
    }
}

/// The dialog on the screen and those that wait for it.
#[derive(Default)]
pub(crate) struct Questions {
    open: Option<Dialog>,
    waiting: VecDeque<About>,
    count: u64,
    /// What had the focus under the dialog.
    below: Option<Control>,
    /// When the user last typed something that was not for a dialog, or that was
    /// ignored because it belongs to that.
    typed: Option<Instant>,
    /// See [`UNSEEN`].
    unseen: Duration,
}

/// How long a dialog takes no keys and no paste after it has come up. Nobody has read it
/// by then, so what comes is meant for what was there before.
const UNSEEN: Duration = Duration::from_millis(300);

/// What the row says about a key or a paste for a question that has closed, while the
/// next one is open. That can be of another server and looks much the same. So nobody is
/// told to send a password again.
const FOR_AN_EARLIER_ONE: &str =
    "Not taken: it was for the question before this one. Read this one first.";

impl Questions {
    pub(super) fn new() -> Self {
        Self {
            // Tests answer at once.
            unseen: if cfg!(test) { Duration::ZERO } else { UNSEEN },
            ..Self::default()
        }
    }
}

impl AppState {
    /// The dialog that is on top of everything.
    pub(crate) fn question(&self) -> Option<&Dialog> {
        self.questions.open.as_ref()
    }

    /// Show something about a login, after the dialogs that are shown already.
    pub(crate) fn ask(&mut self, about: About) {
        self.questions.waiting.push_back(about);
        self.poll_questions();
    }

    /// The focus of what is under the dialog.
    pub(super) fn focus_below(&mut self) -> &mut Option<Control> {
        if self.questions.open.is_some() {
            &mut self.questions.below
        } else {
            &mut self.focus
        }
    }

    /// Close the dialog when `ssh` does not wait any more, and open the next.
    pub(crate) fn poll_questions(&mut self) {
        match &self.questions.open {
            Some(dialog) if dialog.about.is_open() => {}
            None if self.questions.waiting.is_empty() => {}
            _ => {
                let closed = self.questions.open.take();
                let had_one = closed.is_some();
                if let Some(dialog) = closed {
                    dialog.leave(self.questions.unseen);
                }
                self.next_question(had_one);
            }
        }
    }

    /// Open the dialog that waits first, or go back to what is under them.
    fn next_question(&mut self, had_one: bool) {
        self.dirty = true;
        let waiting = &mut self.questions.waiting;
        let next = std::iter::from_fn(|| waiting.pop_front()).find(About::is_open);
        let Some(about) = next else {
            // Something else can have taken the focus in the meantime.
            let below = self.questions.below.take();
            self.focus = self.focus.or(below);
            return;
        };
        if !had_one {
            self.questions.below = self.focus.take();
            self.capture = None;
            self.menu_press = None;
            self.reset_editor_clicks();
            self.revoke_clipboard_target();
            self.folder_end_drag();
        }
        let focus = if about.field_label().is_some() {
            Spot::Field
        } else {
            Spot::Button(about.buttons().1)
        };
        let is_password =
            matches!(&about, About::Question(question) if question.class == Class::Password);
        self.questions.count += 1;
        self.questions.open = Some(Dialog {
            id: self.questions.count,
            since: Instant::now(),
            has_ignored: false,
            about,
            focus,
            is_ticked: is_password,
            scroll: 0,
            press: None,
            typing: self.ssh.as_ref().map(|ssh| ssh.vault().typing()),
        });
    }

    /// What came from the terminal for a question is for that one alone. `None` when it
    /// has closed: then nothing else gets a part of a password.
    pub(super) fn for_open_question(&mut self, input: Input) -> Option<Input> {
        let Input::ForQuestion(question, answering) = input else {
            return Some(input);
        };
        let input = Input::from(answering);
        if self.question().and_then(Dialog::question) == Some(question) {
            return Some(input);
        }
        let is_paste = matches!(input, Input::Secret(_) | Input::PasteRejected(_));
        if is_paste || can_be_typed(&input) {
            self.dropped(is_paste);
        }
        None
    }

    /// Whether ede's own Paste is for a question that has closed, as one of the terminal
    /// would be: the clipboard can have a password that the user has just fetched from
    /// another window. Nothing is pasted then.
    pub(super) fn drops_paste(&mut self) -> bool {
        let vault = self.ssh.as_ref().map(crate::ssh::Ssh::vault);
        let drops = vault.is_some_and(|vault| vault.question_of_paste().is_some());
        if drops {
            self.dropped(true);
        }
        drops
    }

    /// Say that something was for a question that has closed.
    fn dropped(&mut self, is_paste: bool) {
        if self.question().is_some() {
            self.message(FOR_AN_EARLIER_ONE);
        } else {
            self.minor_message(if is_paste {
                "The question is closed; paste dropped"
            } else {
                "The question is closed; typing dropped"
            });
        }
        self.dirty = true;
    }

    /// Say that the dialog on the screen did not take a key or a paste, which was meant
    /// for what is under it.
    fn not_taken(&mut self, is_paste: bool) {
        let dialog = self.questions.open.as_mut();
        if dialog.is_some_and(|dialog| !std::mem::replace(&mut dialog.has_ignored, true)) {
            self.message(if is_paste {
                "Not taken: pasted as the question came up. Paste it again."
            } else {
                "Not taken: typed as the question came up. Type it again."
            });
        }
        self.dirty = true;
    }

    /// Whether `input` belongs to what the user was typing for something else as
    /// the dialog came up. It would become a part of a password, or press a
    /// button. The dialog takes keys once the user has paused.
    pub(super) fn is_typed_below(&mut self, input: &Input) -> bool {
        self.is_typed_below_at(input, Instant::now())
    }

    fn is_typed_below_at(&mut self, input: &Input, now: Instant) -> bool {
        let is_paste = matches!(input, Input::Secret(_));
        // This one is for a file. It began before the dialog came up.
        let is_older = matches!(input, Input::PasteStarted(_));
        if !is_paste && !is_older && !can_be_typed(input) {
            return false;
        }
        let questions = &mut self.questions;
        let Some(dialog) = &questions.open else {
            let is_enter = matches!(input, Input::Key(key) if key.code == KeyCode::Enter);
            let is_in_text = self.focus == Some(Control::Content)
                && self.modal.is_none()
                && self.screen.tab.is_some()
                && self.screen.unconnected.is_none();
            // Enter ends what is typed anywhere else, and can be what the dialog
            // comes from.
            questions.typed = (is_in_text || !is_enter).then_some(now);
            return false;
        };
        let ignores = is_older
            || now.saturating_duration_since(dialog.since) < questions.unseen
            || questions.typed.is_some_and(|typed| now < typed + QUIET);
        if ignores {
            questions.typed = Some(now);
            if !is_older {
                self.not_taken(is_paste);
            }
        }
        ignores && !is_older
    }

    /// Keep the text of the dialog within its lines after a change of size.
    pub(super) fn sync_question(&mut self, layout: &LayoutSnapshot) {
        if let Some(dialog) = &mut self.questions.open {
            dialog.scroll = dialog.scroll.min(layout.question_text().1);
        }
        // Nothing under the dialog follows the pointer.
        self.capture = None;
    }

    /// Take an input while a dialog is open. An input that is not for the
    /// dialog comes back.
    pub(super) fn question_input(
        &mut self,
        input: Input,
        layout: &LayoutSnapshot,
    ) -> Result<(), Input> {
        if !matches!(input, Input::Pointer(_)) {
            self.end_double_click(&input);
        }
        match input {
            Input::Key(key) => self.question_key(key, layout),
            Input::Command(command) => self.question_command(command, layout),
            // Nothing is typed into a dialog that can not be seen.
            Input::Text(_) | Input::Secret(_) if layout.too_small() => {}
            Input::Text(text) => self.question_type(&text),
            Input::Pointer(mouse) | Input::MissedPress(mouse, _) => {
                self.question_pointer(&mouse, layout);
            }
            Input::Secret(secret) => self.question_paste(&secret),
            Input::PasteStarted(cancel) => {
                // It is on its way to a file.
                cancel.cancel();
                self.paste = Some((cancel, PasteTarget::Ignore));
            }
            input => return Err(input),
        }
        Ok(())
    }

    fn question_key(&mut self, key: KeyEvent, layout: &LayoutSnapshot) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        let is_shown = !layout.too_small();
        if let Some(ch) = text(key) {
            // A Space that is still held from before is no answer. Commands
            // such as those of Enter and Escape do not repeat either.
            let is_typed = self.question().map(|dialog| dialog.focus) == Some(Spot::Field);
            if is_shown && (is_typed || key.kind == KeyEventKind::Press) {
                let mut bytes = [0; 4];
                self.question_type(ch.encode_utf8(&mut bytes));
                wipe(&mut bytes);
            }
            return;
        }
        let empties = matches!(key.code, KeyCode::Char('u' | 'U'))
            && (key.modifiers - KeyModifiers::SHIFT) == KeyModifiers::CONTROL;
        if empties && is_shown {
            self.edit_answer(|field| {
                field.clear();
                true
            });
            return;
        }
        if let Some(command) = self.settings.applied.map.command(Context::Dialog, key) {
            self.question_command(command, layout);
        }
    }

    /// Change what is typed. False when the change does not fit.
    fn edit_answer(&mut self, edit: impl FnOnce(&mut Secret) -> bool) {
        let Some(dialog) = &mut self.questions.open else {
            return;
        };
        let field = dialog.field_mut();
        if field.is_some_and(|field| !edit(field)) {
            self.message(&format!(
                "An answer has at most {} bytes",
                crate::text::grouped(crate::ssh::secret::BYTES as u64)
            ));
        }
        self.dirty = true;
    }

    fn question_type(&mut self, text: &str) {
        match self.question().map(|dialog| dialog.focus) {
            Some(Spot::Field) => self.edit_answer(|field| field.push(text)),
            Some(spot) if text == " " => self.press_spot(spot),
            _ => {}
        }
    }

    fn question_paste(&mut self, secret: &Secret) {
        let has_field = self
            .question()
            .is_some_and(|dialog| dialog.field().is_some());
        if !has_field {
            return;
        }
        if let Some(dialog) = &mut self.questions.open {
            dialog.focus = Spot::Field;
        }
        self.edit_answer(|field| field.append(secret));
    }

    fn question_command(&mut self, command: Command, layout: &LayoutSnapshot) {
        let (page, limit) = layout.question_text();
        let Some(dialog) = &mut self.questions.open else {
            return;
        };
        let steps = |backwards| match layout.next(Some(Control::Question(dialog.focus)), backwards)
        {
            Some(Control::Question(spot)) => spot,
            _ => dialog.focus,
        };
        let on_button = matches!(dialog.focus, Spot::Button(_));
        match command {
            Command::Cancel => {
                let (_, escape) = dialog.about.buttons();
                self.finish_question(escape);
            }
            // The layout has no controls in a window that is too small.
            _ if layout.too_small() => {}
            Command::Newline | Command::Activate => match dialog.focus {
                Spot::Field | Spot::Tick => self.finish_question(Answer::Ok),
                spot => self.press_spot(spot),
            },
            Command::Tab | Command::FocusNext => dialog.focus = steps(false),
            Command::PreviousControl | Command::FocusPrevious => dialog.focus = steps(true),
            Command::Move(Movement::Left, _) if on_button => dialog.focus = steps(true),
            Command::Move(Movement::Right, _) if on_button => dialog.focus = steps(false),
            Command::Backspace | Command::FieldBackspace if dialog.focus == Spot::Field => {
                self.edit_answer(|field| {
                    field.pop();
                    true
                });
            }
            Command::Move(movement, _) => {
                let page = page.saturating_sub(1).max(1);
                let up = dialog.scroll.saturating_sub(match movement {
                    Movement::Up => 1,
                    Movement::PageUp => page,
                    Movement::Home | Movement::Start => usize::MAX,
                    _ => 0,
                });
                let down = match movement {
                    Movement::Down => 1,
                    Movement::PageDown => page,
                    Movement::End | Movement::Finish => limit,
                    _ => 0,
                };
                dialog.scroll = (up + down).min(limit);
            }
            _ => {}
        }
        self.dirty = true;
    }

    fn question_pointer(&mut self, mouse: &MouseEvent, layout: &LayoutSnapshot) {
        if !self.mouse_capture || self.repeats_click(mouse, layout) {
            return;
        }
        let (_, limit) = layout.question_text();
        let hit = match layout.hit(mouse.column, mouse.row) {
            Some(Control::Question(spot)) => Some(spot),
            _ => None,
        };
        let Some(dialog) = &mut self.questions.open else {
            return;
        };
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                dialog.press = hit;
                if let Some(spot) = hit {
                    dialog.focus = spot;
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(spot) = dialog.press.take().filter(|spot| hit == Some(*spot)) {
                    self.click_completed();
                    self.press_spot(spot);
                }
            }
            MouseEventKind::ScrollUp => {
                dialog.scroll = dialog.scroll.saturating_add_signed(-WHEEL_LINES);
            }
            MouseEventKind::ScrollDown => {
                dialog.scroll = dialog.scroll.saturating_add_signed(WHEEL_LINES).min(limit);
            }
            _ => return,
        }
        self.dirty = true;
    }

    /// Activate a part of the dialog.
    fn press_spot(&mut self, spot: Spot) {
        match spot {
            Spot::Field => {}
            Spot::Tick => {
                if let Some(dialog) = &mut self.questions.open {
                    dialog.is_ticked = !dialog.is_ticked;
                }
            }
            Spot::Button(answer) => self.finish_question(answer),
        }
        self.dirty = true;
    }

    fn finish_question(&mut self, answer: Answer) {
        if let Some(dialog) = self.questions.open.take() {
            dialog.answer(answer);
            self.next_question(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::{Intent, Modal, tests::window_over},
        document::Cancellation,
        editor::Action,
        ingress::Typist,
        runtime::reconcile_layout,
        ssh::{
            Ssh,
            secret::{PAUSE, Vault},
            tests::Fixture,
        },
        status::{Severity, StatusMessage},
    };
    use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, layout::Rect};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::Receiver,
    };

    const USUAL: Rect = Rect::new(0, 0, 80, 24);
    const NARROW: Rect = Rect::new(0, 0, 60, 24);
    const SMALL: Rect = Rect::new(0, 0, 40, 8);

    const PASSWORD: &str = "rt@web1.example.com's password: ";
    const NEW_SERVER: &str = "The authenticity of host 'web1.example.com (203.0.113.7)' can't be \
         established.\nED25519 key fingerprint is \
         SHA256:Wk8zq1mU0cF3o0y7m2s2vJm0l7cQy4i5Tq8e1b9aXnE.\nThis key is not known by any other \
         names.\nAre you sure you want to continue connecting (yes/no/[fingerprint])? ";

    /// The editor with some text, and dialogs over it.
    struct Window {
        app: AppState,
        area: Rect,
        /// As in the program, a new layout is made only when the state says
        /// that it changed.
        shown: LayoutSnapshot,
        answers: Option<Receiver<(u64, Reply)>>,
        is_open: Arc<AtomicBool>,
        typist: Typist,
        _fixture: Fixture,
    }

    impl Window {
        fn new(area: Rect) -> Self {
            let fixture = Fixture::with("no-ssh-here");
            let (mut app, shown) = window_over("text below");
            let ssh = fixture.ssh();
            let typist = Typist::new(ssh.vault().clone());
            app.ssh = Some(ssh);
            Self {
                app,
                area,
                shown,
                answers: None,
                is_open: Arc::default(),
                typist,
                _fixture: fixture,
            }
        }

        /// With a question, which `change` can adapt.
        fn asked(area: Rect, class: Class, text: &str, change: impl FnOnce(&mut Question)) -> Self {
            let mut window = Self::new(area);
            window.ask(class, text, change);
            window
        }

        fn ask(&mut self, class: Class, text: &str, change: impl FnOnce(&mut Question)) {
            let (mut question, answers, is_open) = Question::for_tests(self.vault(), class, text);
            change(&mut question);
            self.answers = Some(answers);
            self.is_open = is_open;
            self.app.ask(About::Question(question));
        }

        fn ssh(&self) -> &Ssh {
            self.app.ssh.as_ref().unwrap()
        }

        fn vault(&self) -> &Vault {
            self.ssh().vault()
        }

        fn layout(&mut self) -> LayoutSnapshot {
            reconcile_layout(self.area, &mut self.app, &mut self.shown);
            self.shown.clone()
        }

        fn draw(&mut self) -> (Buffer, Option<(u16, u16)>) {
            let layout = self.layout();
            let backend = TestBackend::new(self.area.width, self.area.height);
            let mut terminal = Terminal::new(backend).unwrap();
            let mut cursor = None;
            terminal
                .draw(|frame| crate::ui::render(frame, &self.app, &layout))
                .unwrap();
            if terminal.backend().cursor_visible() {
                let place = terminal.get_cursor_position().unwrap();
                cursor = Some((place.x, place.y));
            }
            (terminal.backend().buffer().clone(), cursor)
        }

        fn screen(&mut self) -> Vec<String> {
            let (buffer, _) = self.draw();
            (0..buffer.area.height)
                .map(|y| {
                    let cells = (0..buffer.area.width).map(|x| buffer[(x, y)].symbol());
                    cells.collect()
                })
                .collect()
        }

        /// The lines of the dialog, with its border.
        fn dialog(&mut self) -> Vec<String> {
            let place = self.layout().overlay.expect("a dialog");
            let lines = self.screen().into_iter();
            lines
                .skip(place.y.into())
                .take(place.height.into())
                .map(|line| {
                    let cells = line.chars().skip(place.x.into());
                    cells.take(place.width.into()).collect()
                })
                .collect()
        }

        /// The dialog without its border and without blanks at the ends.
        fn inside(&mut self) -> Vec<String> {
            let lines = self.dialog();
            let lines = lines[1..lines.len() - 1].iter();
            lines
                .map(|line| line.trim_matches('│').trim_end().to_owned())
                .collect()
        }

        fn focus(&self) -> Spot {
            self.app.question().expect("a dialog").focus
        }

        fn typed(&self) -> String {
            let dialog = self.app.question().expect("a dialog");
            dialog.field().expect("a field").read(str::to_owned)
        }

        fn input(&mut self, input: Input) -> Option<Intent> {
            let layout = self.layout();
            self.app.input(input, &layout)
        }

        /// ede takes what the terminal has sent. This is what comes of it for the rest
        /// of the program.
        fn takes(&mut self) -> Vec<Intent> {
            let mut intents = Vec::new();
            while let Some(input) = self.typist.next() {
                intents.extend(self.input(input));
            }
            intents
        }

        /// The user types or pastes this, as the terminal sends it.
        fn sends(&mut self, text: &str) -> Vec<Intent> {
            self.typist.sends(text.as_bytes());
            self.takes()
        }

        /// Whether a letter that is typed now goes into the document.
        fn types_into_text(&mut self) -> bool {
            match self.sends("z").as_slice() {
                [] => false,
                [Intent::Editor(Action::Insert(text))] if text == "z" => true,
                other => panic!("{other:?}"),
            }
        }

        /// `ssh` does not wait for the answer any more.
        fn closes(&mut self, is_open: &AtomicBool) {
            is_open.store(false, Ordering::Release);
            self.app.poll_questions();
        }

        fn status(&self) -> String {
            let status = self.app.screen_status(&self.app.screen.clone());
            status.text().to_owned()
        }

        fn key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
            let intent = self.input(Input::Key(KeyEvent::new(code, modifiers)));
            assert!(intent.is_none(), "{code:?}");
        }

        fn press(&mut self, code: KeyCode) {
            self.key(code, KeyModifiers::NONE);
        }

        fn text(&mut self, text: &str) {
            for ch in text.chars() {
                self.press(KeyCode::Char(ch));
            }
        }

        fn mouse(&mut self, kind: MouseEventKind, (column, row): (u16, u16)) {
            let modifiers = KeyModifiers::NONE;
            self.input(Input::Pointer(MouseEvent {
                kind,
                column,
                row,
                modifiers,
            }));
        }

        fn place(&mut self, spot: Spot) -> (u16, u16) {
            let layout = self.layout();
            let area = layout.target_area(Control::Question(spot));
            let area = area.expect("it is on the screen");
            (area.x, area.y)
        }

        fn click(&mut self, spot: Spot) {
            let place = self.place(spot);
            self.app.forget_click();
            self.mouse(MouseEventKind::Down(MouseButton::Left), place);
            self.mouse(MouseEventKind::Up(MouseButton::Left), place);
        }

        /// The answer that was given, with what was typed.
        fn answer(&self) -> Option<String> {
            let answers = self.answers.as_ref().expect("a question");
            let (_, reply) = answers.try_recv().ok()?;
            Some(match reply {
                Reply::Text(text, remember) => {
                    format!("{} {remember}", text.read(str::to_owned))
                }
                other => format!("{other:?}"),
            })
        }
    }

    /// A question that comes up while the user types into the document takes nothing of
    /// that: a letter would be a part of the password, and a Space press [Cancel].
    #[test]
    fn a_question_takes_keys_after_a_pause() {
        let letter = |ch| Input::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        let enter = || Input::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let shown = Instant::now();
        let at = |after: u64| shown + Duration::from_millis(after);
        let mut window = Window::new(USUAL);
        let ignores = |window: &mut Window, input: Input, after: u64| {
            window.app.is_typed_below_at(&input, at(after))
        };
        // Nothing was typed before.
        window.ask(Class::Password, PASSWORD, |_| {});
        assert!(!ignores(&mut window, letter('a'), 0));
        window.click(Spot::Button(Answer::Cancel));
        // Enter ends what was typed in a dialog, or presses the button that this
        // comes from.
        window.app.focus = Some(Control::Sessions);
        assert!(!ignores(&mut window, letter('a'), 0));
        assert!(!ignores(&mut window, enter(), 100));
        window.ask(Class::Password, PASSWORD, |_| {});
        assert!(!ignores(&mut window, letter('a'), 200));
        window.click(Spot::Button(Answer::Cancel));
        // Any key goes on in the text, Enter as well.
        window.app.focus = Some(Control::Content);
        window.app.screen.tab = Some(crate::editor::TabId(1));
        assert!(!ignores(&mut window, enter(), 300));
        window.ask(Class::Password, PASSWORD, |_| {});
        assert!(ignores(&mut window, letter('b'), 700));
        assert!(
            window
                .app
                .screen_status(&window.app.screen.clone())
                .text()
                .contains("Not taken")
        );
        assert!(ignores(&mut window, enter(), 1_100));
        let escape = Input::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!ignores(&mut window, escape, 1_200));
        assert!(ignores(&mut window, Input::Text("x".into()), 1_500));
        assert!(!ignores(&mut window, letter('c'), 2_000));
        assert!(!ignores(&mut window, letter('d'), 2_010));
        window.click(Spot::Button(Answer::Cancel));

        // Nobody answers a dialog that has just come up.
        window.app.questions.typed = None;
        window.app.questions.unseen = UNSEEN;
        window.ask(Class::Password, PASSWORD, |_| {});
        let since = window.app.questions.open.as_ref().unwrap().since;
        let mut at = |after| {
            let at = since + Duration::from_millis(after);
            window.app.is_typed_below_at(&letter('e'), at)
        };
        assert_eq!([100, 500, 1_000].map(&mut at), [true, true, false]);

        // The same in the program, whose clock goes on.
        let mut window = Window::new(USUAL);
        window.input(letter('t'));
        window.ask(Class::Password, PASSWORD, |_| {});
        window.text("ext ");
        window.press(KeyCode::Enter);
        assert_eq!((window.typed(), window.answer()), (String::new(), None));
        std::thread::sleep(QUIET);
        window.text("secret");
        window.press(KeyCode::Enter);
        assert_eq!(window.answer().as_deref(), Some("secret true"));
    }

    /// A question closes by itself while the user answers it, or as they begin. What they
    /// type and paste until they pause can be a password. It is not for the document, not
    /// for the next question, and not for a file.
    #[test]
    fn what_is_typed_for_a_question_is_for_nothing_else() {
        let begun = [
            ("", ""),
            ("pass", "pass"),
            ("\x1b[200~pass\x1b[201~", "pass"),
        ];
        let rest = [
            ("word", "typed"),
            ("\r", "typed"),
            // Backspace, Left and Ctrl+U.
            ("\x7f\x1b[D\x15", "typed"),
            ("\x1b[200~word\x1b[201~", "pasted"),
            // This is no answer.
            ("\x1b[200~two\rlines\x1b[201~", "pasted"),
        ];
        for class in [Class::Password, Class::Passphrase, Class::Other] {
            for (begun, typed) in begun {
                for (rest, how) in rest {
                    for has_next in [false, true] {
                        goes_nowhere(class, begun, typed, rest, how, has_next);
                    }
                }
            }
        }
    }

    /// The user sends `begun`, which is `typed` then, and `rest` as the question closes
    /// and afterwards.
    fn goes_nowhere(class: Class, begun: &str, typed: &str, rest: &str, how: &str, has_next: bool) {
        let case = format!("{class:?}, {begun:?}, {rest:?}, {has_next}");
        let mut window = Window::asked(USUAL, class, PASSWORD, |_| {});
        let is_open = window.is_open.clone();
        if has_next {
            window.ask(Class::Password, PASSWORD, |_| {});
        }
        assert!(window.sends(begun).is_empty(), "{case}");
        assert_eq!(window.typed(), typed, "{case}");
        // This is on its way by then.
        window.typist.sends(rest.as_bytes());
        window.closes(&is_open);
        assert_eq!(window.app.question().is_some(), has_next, "{case}");
        for round in 0..3 {
            let intents = window.takes();
            assert!(intents.is_empty(), "{case}: {intents:?}");
            let expected = match (has_next, how) {
                (false, "pasted") => "The question is closed; paste dropped",
                (false, _) => "The question is closed; typing dropped",
                // Nobody is asked to send it again: this one can be of another server.
                (true, _) => FOR_AN_EARLIER_ONE,
            };
            assert_eq!(window.status(), expected, "{case}, {round}");
            // The user looks for the next key.
            window.typist.pauses(PAUSE * 2 / 3);
            window.typist.sends(rest.as_bytes());
        }
        let intents = window.takes();
        assert!(intents.is_empty(), "{case}: {intents:?}");
        if has_next {
            assert_eq!((window.typed(), window.answer()), (String::new(), None));
        }
        assert!(window.vault().is_wiped(), "{case}");
        window.typist.pauses(PAUSE);
        assert_eq!(window.types_into_text(), !has_next, "{case}");
        if has_next {
            assert_eq!(window.typed(), "z", "{case}");
        }
    }

    const PASTE: &str = "\x1b[200~secret\x1b[201~";
    /// The terminal says that it has the focus no more, and has it again.
    const AWAY: &str = "\x1b[O";
    const BACK: &str = "\x1b[I";

    /// The question closes while the user is in another window, where they stay for long.
    fn away(has_next: bool) -> Window {
        let mut window = Window::asked(USUAL, Class::Password, PASSWORD, |_| {});
        let is_open = window.is_open.clone();
        if has_next {
            window.ask(Class::Password, PASSWORD, |_| {});
        }
        assert!(window.sends(AWAY).is_empty());
        window.closes(&is_open);
        window.typist.pauses(PAUSE * 100);
        window
    }

    /// The user looks for the password in another window, and the question closes
    /// meanwhile. What they paste as they are back is for it, however long they were away.
    /// Nobody fetches what they type from there, so they can go on with the text at once.
    #[test]
    fn a_password_from_another_window_is_for_its_question() {
        for has_next in [false, true] {
            // Some terminals do not say that they have the focus again.
            for back in [BACK, ""] {
                let case = format!("{has_next}, {back:?}");
                let mut window = away(has_next);
                assert!(window.sends(back).is_empty(), "{case}");
                window.typist.pauses(PAUSE * 2 / 3);
                let intents = window.sends(PASTE);
                assert!(intents.is_empty(), "{case}: {intents:?}");
                let expected = match has_next {
                    false => "The question is closed; paste dropped",
                    true => FOR_AN_EARLIER_ONE,
                };
                assert_eq!(window.status(), expected, "{case}");
                if !back.is_empty() {
                    // So is what follows it.
                    window.typist.pauses(PAUSE * 2 / 3);
                    let intents = window.sends("\r");
                    assert!(intents.is_empty(), "{case}: {intents:?}");
                }
                assert!(window.vault().is_wiped(), "{case}");
                if has_next {
                    assert_eq!((window.typed(), window.answer()), (String::new(), None));
                }
                // They have been back for long enough.
                window.typist.pauses(PAUSE);
                assert_eq!(window.sends(PASTE).len(), usize::from(!has_next), "{case}");
                assert_eq!(window.types_into_text(), !has_next, "{case}");
            }
        }
        let mut window = away(false);
        window.sends(BACK);
        assert!(window.types_into_text());
        window.typist.pauses(PAUSE);
        assert_eq!(window.sends(PASTE).len(), 1);
    }

    /// The next question looks the same but for the name of its server, and nobody has
    /// read it as they come back. What they type is not for that server, and neither is
    /// what a password manager types for them.
    #[test]
    fn a_password_typed_on_the_return_is_for_no_other_server() {
        // Some terminals do not say that they have the focus again.
        for (back, pause) in [(BACK, PAUSE * 2 / 3), ("", PAUSE * 100)] {
            let mut window = away(true);
            assert!(window.sends(back).is_empty());
            window.typist.pauses(pause);
            assert!(window.sends("secret\r").is_empty());
            assert_eq!(window.status(), FOR_AN_EARLIER_ONE, "{back:?}");
            assert_eq!((window.typed(), window.answer()), (String::new(), None));
            assert!(window.vault().is_wiped());
            window.typist.pauses(PAUSE);
            assert!(window.sends("secret\r").is_empty());
            assert_eq!(window.answer().as_deref(), Some("secret true"), "{back:?}");
        }
    }

    /// ede's own Paste takes the text from the clipboard of the computer. That can be the
    /// password too.
    #[test]
    fn a_paste_of_ede_on_the_return_is_for_the_closed_question() {
        for key in ["\x16", "\x1b[118;9u"] {
            for has_next in [false, true] {
                let case = format!("{key:?}, next question: {has_next}");
                let mut window = away(has_next);
                window.sends(BACK);
                window.typist.pauses(PAUSE * 2 / 3);
                let intents = window.sends(key);
                assert!(intents.is_empty(), "{case}: {intents:?}");
                let expected = match has_next {
                    false => "The question is closed; paste dropped",
                    true => FOR_AN_EARLIER_ONE,
                };
                assert_eq!(window.status(), expected, "{case}");
                window.typist.pauses(PAUSE);
                let pastes = matches!(
                    window.sends(key).as_slice(),
                    [Intent::Editor(Action::Command(Command::Paste))]
                );
                assert_eq!(pastes, !has_next, "{case}");
            }
        }
    }

    /// The question closes as the user is on the way to the other window. They have a whole
    /// second as they are back, and not what was left of the one before.
    #[test]
    fn the_second_after_the_return_is_a_whole_one() {
        for has_next in [false, true] {
            let mut window = Window::asked(USUAL, Class::Password, PASSWORD, |_| {});
            let is_open = window.is_open.clone();
            if has_next {
                window.ask(Class::Password, PASSWORD, |_| {});
            }
            window.closes(&is_open);
            window.typist.pauses(PAUSE * 9 / 10);
            window.sends(AWAY);
            window.typist.pauses(PAUSE * 100);
            window.sends(BACK);
            window.typist.pauses(PAUSE * 9 / 10);
            let intents = window.sends(PASTE);
            assert!(intents.is_empty(), "{has_next}: {intents:?}");
            assert!(window.vault().is_wiped(), "{has_next}");
        }
        // Once it is over, a look at another window does not bring it back.
        let mut window = Window::asked(USUAL, Class::Password, PASSWORD, |_| {});
        let is_open = window.is_open.clone();
        window.closes(&is_open);
        window.typist.pauses(PAUSE);
        window.sends(AWAY);
        window.sends(BACK);
        assert_eq!(window.sends(PASTE).len(), 1);
    }

    /// The servers of two questions go away one shortly after the other.
    #[test]
    fn two_questions_close_while_the_first_is_answered() {
        let mut window = Window::asked(USUAL, Class::Password, PASSWORD, |_| {});
        let is_open = window.is_open.clone();
        window.ask(Class::Password, PASSWORD, |_| {});
        window.sends("pass");
        window.closes(&is_open);
        window.typist.pauses(PAUSE / 2);
        let is_open = window.is_open.clone();
        window.closes(&is_open);
        assert!(window.app.question().is_none());
        window.typist.pauses(PAUSE * 2 / 3);
        assert!(!window.types_into_text());
        // Escape is no part of an answer. It works at once, for the question that is
        // open then.
        window.ask(Class::Password, PASSWORD, |_| {});
        assert!(window.sends("\x1b").is_empty());
        assert_eq!(window.answer().as_deref(), Some("Cancel"));
        window.typist.pauses(PAUSE);
        assert!(window.types_into_text());
    }

    /// Escape was for the question that has closed by the time that ede takes it. It ends
    /// no other login.
    #[test]
    fn escape_is_for_the_question_that_was_open() {
        for has_next in [false, true] {
            let mut window = Window::asked(USUAL, Class::Password, PASSWORD, |_| {});
            let is_open = window.is_open.clone();
            if has_next {
                window.ask(Class::Password, PASSWORD, |_| {});
            }
            window.typist.sends(b"pass\x1b");
            window.closes(&is_open);
            let intents = window.takes();
            assert!(intents.is_empty(), "{has_next}: {intents:?}");
            assert_eq!(window.app.question().is_some(), has_next);
            if has_next {
                assert_eq!(window.answer(), None);
            }
        }
    }

    /// What the user ends is over at once. Only what was on its way is for that alone.
    #[test]
    fn the_user_goes_on_after_an_answer() {
        let mut window = Window::asked(USUAL, Class::Password, PASSWORD, |_| {});
        assert!(window.sends("word\r").is_empty());
        assert_eq!(window.answer().as_deref(), Some("word true"));
        assert!(window.types_into_text());
        std::thread::sleep(QUIET);
        window.ask(Class::Password, PASSWORD, |_| {});
        assert!(window.sends("word\rs").is_empty());
        assert_eq!(window.status(), "The question is closed; typing dropped");
        assert!(window.types_into_text());
    }

    /// Nobody types an answer for a question that has no field. Most notices close by
    /// themselves, and what the user types for the document goes on.
    #[test]
    fn a_question_without_a_field_takes_nothing_with_it() {
        for class in [Class::Notice, Class::Confirm, Class::NewServer] {
            let mut window = Window::new(USUAL);
            assert!(window.types_into_text());
            window.ask(class, NEW_SERVER, |_| {});
            assert!(!window.types_into_text());
            let is_open = window.is_open.clone();
            window.closes(&is_open);
            assert!(window.types_into_text(), "{class:?}");
            let paste = window.sends("\x1b[200~text\x1b[201~");
            assert!(
                matches!(
                    paste.as_slice(),
                    [Intent::Editor(Action::ForTab(_, action))] if matches!(**action, Action::Paste(_))
                ),
                "{class:?}: {paste:?}"
            );

            // It does not end what goes on for the question before it.
            window.ask(Class::Password, PASSWORD, |_| {});
            let is_open = window.is_open.clone();
            window.ask(class, NEW_SERVER, |_| {});
            window.closes(&is_open);
            let is_open = window.is_open.clone();
            window.closes(&is_open);
            assert!(!window.types_into_text(), "{class:?}");
        }
    }

    /// What comes before anybody can have read a question is not for it. Nor does it take
    /// anything with it when it closes again.
    #[test]
    fn nobody_answers_what_they_have_not_seen() {
        let paste = "\x1b[200~text\x1b[201~";
        let mut window = Window::new(USUAL);
        window.app.questions.unseen = UNSEEN;
        window.ask(Class::Password, PASSWORD, |_| {});
        assert!(window.sends(paste).is_empty());
        assert_eq!(
            window.status(),
            "Not taken: pasted as the question came up. Paste it again."
        );
        std::thread::sleep(UNSEEN + Duration::from_millis(20));
        // This ends what was pasted.
        assert!(window.sends("\r").is_empty());
        assert_eq!((window.typed(), window.answer()), (String::new(), None));
        std::thread::sleep(QUIET);
        window.sends(&format!("{paste}\r"));
        assert_eq!(window.answer().as_deref(), Some("text true"));

        window.ask(Class::Password, PASSWORD, |_| {});
        let is_open = window.is_open.clone();
        window.closes(&is_open);
        assert!(window.types_into_text());
    }

    /// The question comes up while the user pastes into the document.
    #[test]
    fn a_paste_for_the_document_is_no_answer() {
        let mut window = Window::new(USUAL);
        window.typist.sends(b"\x1b[200~te");
        window.ask(Class::Password, PASSWORD, |_| {});
        assert!(window.sends("xt\x1b[201~\r").is_empty());
        assert_eq!((window.typed(), window.answer()), (String::new(), None));

        // The terminal sends this one after the question has come up.
        let mut window = Window::new(USUAL);
        assert!(window.types_into_text());
        window.ask(Class::Password, PASSWORD, |_| {});
        assert!(window.sends("\x1b[200~text\x1b[201~\r").is_empty());
        assert!(window.status().starts_with("Not taken: pasted as"));
        assert_eq!((window.typed(), window.answer()), (String::new(), None));

        // The user ends with Enter what they pasted before that.
        let mut window = Window::new(USUAL);
        assert_eq!(window.sends("\x1b[200~text\x1b[201~").len(), 1);
        window.ask(Class::Password, PASSWORD, |_| {});
        assert!(window.sends("\r").is_empty());
        assert_eq!(window.answer(), None);
    }

    /// The row says why the login ended, or what became of a save. That is worth more
    /// than that a key went nowhere.
    #[test]
    fn what_happened_on_the_server_stays_in_the_row() {
        const DROPPED: &str = "The question is closed; typing dropped";
        const REASON: &str = "web1 needs you: ssh stopped. Use Reconnect.";
        const OUTCOME: &str = "Save failed: web1 stopped answering twice.";
        for expected in [DROPPED, REASON, OUTCOME] {
            let mut window = Window::asked(USUAL, Class::Password, PASSWORD, |_| {});
            window.app.message("Copied");
            let is_open = window.is_open.clone();
            window.closes(&is_open);
            match expected {
                REASON => window.app.connection_message(REASON),
                OUTCOME => {
                    let outcome = StatusMessage::new(Severity::Error, OUTCOME);
                    window.app.show_outcome(outcome);
                }
                _ => {}
            }
            window.sends("word");
            assert_eq!(window.status(), expected);
            window.typist.pauses(PAUSE);
            assert!(window.types_into_text());
            assert_ne!(window.status(), expected);
        }
    }

    /// Save All can end while the user types a password. The list that comes up below
    /// takes nothing of that, and it takes no keys as it comes into sight.
    #[test]
    fn a_password_goes_on_over_the_list_of_save_all() {
        use crate::editor::{Event, NotSaved, SaveAllReport, TabId};
        let mut window = Window::asked(USUAL, Class::Password, PASSWORD, |_| {});
        window.text("s3");
        let report = SaveAllReport {
            session: None,
            label: "docs".into(),
            server: None,
            saved: 1,
            left: vec![NotSaved {
                tab: TabId(1),
                label: "a.txt".into(),
                folder: None,
                reason: "changed on disk".into(),
            }],
            unnamed: Vec::new(),
            stopped: None,
        };
        let report = std::sync::Arc::new(report);
        window.app.event(Event::SavedAll(None, report));
        let most = crate::app::save_all::QUIET * 2 / 3;
        for text in ["cr", "et"] {
            window.text(text);
            std::thread::sleep(most);
        }
        assert_eq!(window.typed(), "s3cret");
        window.app.questions.open = None;
        assert!(window.app.is_typed_before(&Input::Text("x".into())));
    }

    /// Check C15: the dialog of the specification, cell by cell.
    #[test]
    fn a_password_is_asked_for() {
        let mut window = Window::asked(USUAL, Class::Password, PASSWORD, |_| {});
        assert_eq!(
            window.dialog().join("\n"),
            "\
┌ SSH: web1 · Password ────────────────────────────────────────────────┐
│                                                                      │
│ rt@web1.example.com's password:                                      │
│                                                                      │
│ Password                                                             │
│                                                                      │
│ [x] Remember until ede closes                                        │
│     Kept in memory only. Never written to disk.                      │
│                                                                      │
│ [OK]  [Cancel]                                                       │
└──────────────────────────────────────────────────────────────────────┘"
        );
        window.text("s3cret p4ß");
        let lines = window.inside();
        assert_eq!(lines[3], " Password  **********");
        let (_, cursor) = window.draw();
        let (x, y) = window.place(Spot::Field);
        assert_eq!(cursor, Some((x + 10, y)));
        // Nothing of it is anywhere on the screen.
        assert!(!window.screen().join("").contains("s3c"));
        window.press(KeyCode::Enter);
        assert_eq!(window.answer().as_deref(), Some("s3cret p4ß true"));
        assert!(window.app.question().is_none());
        assert!(window.vault().is_wiped());
    }

    /// What was printed before the question is above it.
    #[test]
    fn lines_before_a_question_are_above_it() {
        let mut window = Window::asked(NARROW, Class::Password, PASSWORD, |question| {
            question.before = vec![
                "Authorized users only. Everything that happens here is written down.".into(),
                "Permission denied, please try again.".into(),
            ];
            question.name = "a name that is a lot longer than the dialog is wide, so it is \
                             cut before what the dialog is about"
                .into();
        });
        let lines = window.dialog();
        assert_eq!(
            lines[0],
            "┌ SSH: a name that is a lot longer than th… · Password ┐"
        );
        assert_eq!(
            window.inside()[..7],
            [
                "",
                "   Authorized users only. Everything that happens",
                "   here is written down.",
                "   Permission denied, please try again.",
                "",
                " rt@web1.example.com's password:",
                "",
            ]
        );
    }

    /// Check C15: the keys of the dialog.
    #[test]
    fn the_keys_of_a_password_dialog() {
        let mut window = Window::asked(USUAL, Class::Password, PASSWORD, |_| {});
        assert_eq!(window.focus(), Spot::Field);
        window.text("abc");
        window.press(KeyCode::Backspace);
        assert_eq!(window.typed(), "ab");
        window.key(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(window.typed(), "");
        window.text("pw");
        let order = [
            Spot::Tick,
            Spot::Button(Answer::Ok),
            Spot::Button(Answer::Cancel),
            Spot::Field,
        ];
        for spot in order {
            window.press(KeyCode::Tab);
            assert_eq!(window.focus(), spot);
        }
        for spot in order.into_iter().rev().skip(1) {
            window.press(KeyCode::BackTab);
            assert_eq!(window.focus(), spot);
        }
        // Space belongs to the box and the buttons there, and to the text here.
        window.press(KeyCode::Char(' '));
        assert!(!window.app.question().unwrap().is_ticked);
        assert_eq!(window.inside()[5], " [ ] Remember until ede closes");
        window.press(KeyCode::Char('x'));
        assert_eq!(window.typed(), "pw");
        window.press(KeyCode::Enter);
        assert_eq!(window.answer().as_deref(), Some("pw false"));

        for (keys, answer) in [
            (&[KeyCode::Esc][..], "Cancel"),
            (&[KeyCode::BackTab, KeyCode::Enter], "Cancel"),
            (&[KeyCode::BackTab, KeyCode::Char(' ')], "Cancel"),
            (&[KeyCode::BackTab, KeyCode::Left, KeyCode::Enter], " true"),
            (
                &[
                    KeyCode::Tab,
                    KeyCode::Tab,
                    KeyCode::Right,
                    KeyCode::Char(' '),
                ],
                "Cancel",
            ),
        ] {
            window.ask(Class::Password, PASSWORD, |_| {});
            for code in keys {
                window.press(*code);
            }
            assert_eq!(window.answer().as_deref(), Some(answer), "{keys:?}");
        }
    }

    /// An answer that does not fit is not cut.
    #[test]
    fn an_answer_has_a_limit() {
        let mut window = Window::asked(USUAL, Class::Password, PASSWORD, |_| {});
        let most = "x".repeat(crate::ssh::secret::BYTES);
        window.text(&most);
        assert!(!window.screen()[23].contains("at most"));
        window.text("y");
        assert_eq!(window.typed(), most);
        let status = window.screen().remove(23);
        assert!(
            status.contains("An answer has at most 1,024 bytes"),
            "{status}"
        );
        // The field shows its end, where the cursor is.
        let (_, cursor) = window.draw();
        let layout = window.layout();
        let area = layout
            .target_area(Control::Question(Spot::Field))
            .expect("a field");
        assert_eq!(cursor, Some((area.right() - 1, area.y)));
    }

    /// Check C15: the other places of the box and the text in it.
    #[test]
    fn a_password_that_can_not_be_remembered_says_why() {
        for (remember, expected) in [
            (
                Remember::UnknownServer,
                &[
                    " Not remembered: this target does not check the server's",
                    " identity (UserKnownHostsFile=/dev/null).",
                ][..],
            ),
            (
                Remember::NoLockedMemory,
                &[" Not remembered: this system does not allow locked memory."],
            ),
            (Remember::Never, &[]),
        ] {
            let change = |question: &mut Question| question.remember = remember;
            let mut window = Window::asked(USUAL, Class::Password, PASSWORD, change);
            let mut lines = vec!["", " rt@web1.example.com's password:", "", " Password"];
            if !expected.is_empty() {
                lines.push("");
                // The first of them ends elsewhere on a wide window.
                lines.extend(expected);
            }
            lines.extend(["", " [OK]  [Cancel]"]);
            let shown = window.inside();
            let joined = |lines: &[String]| {
                let words = lines.iter().flat_map(|line| line.split_whitespace());
                words.collect::<Vec<_>>().join(" ")
            };
            let expected: Vec<_> = lines.iter().map(|line| (*line).to_owned()).collect();
            assert_eq!(joined(&shown), joined(&expected), "{shown:?}");
            window.press(KeyCode::Tab);
            assert_eq!(window.focus(), Spot::Button(Answer::Ok), "there is no box");
            window.press(KeyCode::BackTab);
            window.text("pw");
            window.press(KeyCode::Enter);
            assert_eq!(window.answer().as_deref(), Some("pw false"));
        }
    }

    #[test]
    fn a_passphrase_is_never_remembered() {
        let text = "Enter passphrase for key '/home/rt/.ssh/id_ed25519': ";
        let mut window = Window::asked(USUAL, Class::Passphrase, text, |question| {
            question.again = true;
        });
        assert_eq!(
            window.dialog().join("\n"),
            "\
┌ SSH: web1 · Key passphrase ──────────────────────────────────────────┐
│                                                                      │
│ ede: that passphrase did not open the key.                           │
│                                                                      │
│ Enter passphrase for key '/home/rt/.ssh/id_ed25519':                 │
│                                                                      │
│ Passphrase                                                           │
│                                                                      │
│ Tip: ssh-add in a terminal gives the key to ssh-agent, and nothing   │
│ asks again.                                                          │
│                                                                      │
│ [OK]  [Cancel]                                                       │
└──────────────────────────────────────────────────────────────────────┘"
        );
        window.text("open");
        window.press(KeyCode::Enter);
        assert_eq!(window.answer().as_deref(), Some("open false"));
    }

    #[test]
    fn a_code_can_be_shown_while_it_is_typed() {
        let text = "(rt@web1) Duo two-factor login\n\n 1. Push   (phone)\n 2. Call\n\nPasscode: ";
        let mut window = Window::asked(USUAL, Class::Other, text, |_| {});
        assert_eq!(
            window.dialog().join("\n"),
            "\
┌ SSH: web1 · Question ────────────────────────────────────────────────┐
│                                                                      │
│ (rt@web1) Duo two-factor login                                       │
│                                                                      │
│  1. Push   (phone)                                                   │
│  2. Call                                                             │
│                                                                      │
│ Passcode:                                                            │
│                                                                      │
│ Answer                                                               │
│                                                                      │
│ [ ] Show what I type                                                 │
│                                                                      │
│ [OK]  [Cancel]                                                       │
└──────────────────────────────────────────────────────────────────────┘"
        );
        window.text("12日本");
        assert_eq!(window.inside()[8], " Answer  ****");
        window.click(Spot::Tick);
        // A wide character has a second, empty cell in the buffer.
        assert_eq!(window.inside()[8].replace(' ', ""), "Answer12日本");
        let (x, y) = window.place(Spot::Field);
        window.click(Spot::Field);
        let (_, cursor) = window.draw();
        assert_eq!(cursor, Some((x + 6, y)));
        // A long one shows its end.
        window.text(&format!("{}end", "-".repeat(80)));
        assert!(window.inside()[8].ends_with("--end"));
        window.press(KeyCode::Enter);
        let answer = window.answer().unwrap();
        assert!(answer.starts_with("12日本---") && answer.ends_with("end false"));
    }

    /// Check C15: nobody trusts a server by accident.
    #[test]
    fn a_new_server_is_shown_with_its_fingerprint() {
        let mut window = Window::asked(USUAL, Class::NewServer, NEW_SERVER, |_| {});
        assert_eq!(
            window.dialog().join("\n"),
            "\
┌ SSH: web1 · New server ──────────────────────────────────────────────┐
│                                                                      │
│ ssh does not know this server yet. It says:                          │
│                                                                      │
│ The authenticity of host 'web1.example.com (203.0.113.7)' can't be   │
│ established.                                                         │
│ ED25519 key fingerprint is                                           │
│ SHA256:Wk8zq1mU0cF3o0y7m2s2vJm0l7cQy4i5Tq8e1b9aXnE.                  │
│ This key is not known by any other names.                            │
│                                                                      │
│ Compare the fingerprint with the one the server's administrator gave │
│ you. If you accept, ssh saves the key and refuses to connect if it   │
│ ever changes.                                                        │
│                                                                      │
│ [Accept and Connect]  >Cancel<                                       │
└──────────────────────────────────────────────────────────────────────┘"
        );
        // A key that was meant for something else.
        window.press(KeyCode::Enter);
        assert_eq!(window.answer().as_deref(), Some("Cancel"));

        window.ask(Class::NewServer, NEW_SERVER, |_| {});
        window.press(KeyCode::Esc);
        assert_eq!(window.answer().as_deref(), Some("Cancel"));
        window.ask(Class::NewServer, NEW_SERVER, |_| {});
        window.text("yes");
        assert_eq!(window.answer(), None);
        window.press(KeyCode::BackTab);
        window.press(KeyCode::Enter);
        assert_eq!(window.answer().as_deref(), Some("Yes"));
    }

    #[test]
    fn a_question_with_two_answers_and_a_notice() {
        let text = "Allow use of key id_ed25519?";
        let mut window = Window::asked(USUAL, Class::Confirm, text, |_| {});
        assert_eq!(
            window.inside(),
            ["", " Allow use of key id_ed25519?", "", " [Yes]  >No<"]
        );
        window.press(KeyCode::Esc);
        assert_eq!(window.answer().as_deref(), Some("No"));
        window.ask(Class::Confirm, text, |_| {});
        window.click(Spot::Button(Answer::Yes));
        assert_eq!(window.answer().as_deref(), Some("Yes"));

        let text = "Confirm user presence for key ED25519-SK SHA256:abc";
        window.ask(Class::Notice, text, |_| {});
        assert_eq!(
            window.inside(),
            [
                "",
                " Confirm user presence for key ED25519-SK SHA256:abc",
                "",
                " >Cancel<"
            ]
        );
        // The user touched the key, and `ssh` ended its helper.
        window.is_open.store(false, Ordering::Release);
        window.app.poll_settings(None);
        assert!(window.app.question().is_none());
        assert_eq!(window.app.focus, Some(Control::Content));
    }

    /// Check C7: what a user is told when the server's key changed.
    #[test]
    fn a_changed_key_is_explained() {
        let mut window = Window::new(USUAL);
        let mut changed = ChangedKey {
            host: "web1".into(),
            command: Some("ssh-keygen -f '/home/rt/.ssh/known_hosts' -R 'web1.example.com'".into()),
            offending: Some("Offending ED25519 key in /home/rt/.ssh/known_hosts:12".into()),
        };
        let show = |window: &mut Window, changed: &ChangedKey| {
            window.app.ask(About::KeyChanged {
                name: "web1".into(),
                changed: changed.clone(),
            });
        };
        show(&mut window, &changed);
        assert_eq!(
            window.dialog().join("\n"),
            "\
┌ SSH: web1 · Server key changed ──────────────────────────────────────┐
│                                                                      │
│ The key that identifies web1 is not the one ssh saved earlier, so    │
│ ssh refused to connect. ede will not try again by itself.            │
│                                                                      │
│ This happens when a server is reinstalled. It also happens when      │
│ someone is in between you and the server. Ask the server's           │
│ administrator which it is. If the new key is right, remove the old   │
│ one in a terminal and connect again:                                 │
│                                                                      │
│   ssh-keygen -f '/home/rt/.ssh/known_hosts' -R 'web1.example.com'    │
│                                                                      │
│ ssh: Offending ED25519 key in /home/rt/.ssh/known_hosts:12           │
│                                                                      │
│ >OK<                                                                 │
└──────────────────────────────────────────────────────────────────────┘"
        );
        window.press(KeyCode::Esc);
        assert!(window.app.question().is_none());
        changed.command = None;
        changed.offending = None;
        show(&mut window, &changed);
        let text = window.inside().join("\n");
        assert!(
            !text.contains("terminal") && !text.contains("ssh:"),
            "{text}"
        );
        assert!(text.contains("remove the old"), "{text}");
        window.press(KeyCode::Enter);
        assert!(window.app.question().is_none());
    }

    /// Check C15: at the smallest size, everything that takes an answer is on
    /// the screen, and the text scrolls.
    #[test]
    fn a_small_window_scrolls_the_text() {
        let mut window = Window::asked(SMALL, Class::Password, PASSWORD, |question| {
            question.before = vec!["Permission denied, please try again.".into()];
        });
        assert_eq!(
            window.dialog(),
            [
                "┌ SSH: web1 · Password ────────────┐",
                "│   Permission denied, please try ↓│",
                "│ Password                         │",
                "│ [x] Remember until ede closes    │",
                "│ [OK]  [Cancel]                   │",
                "└──────────────────────────────────┘",
            ]
        );
        window.press(KeyCode::End);
        assert_eq!(window.dialog()[1], "│ rt@web1.example.com's password: ↑│");
        window.press(KeyCode::Up);
        window.press(KeyCode::Up);
        assert_eq!(window.dialog()[1], "│   again.                        ↕│");
        // Typing goes on while the text is elsewhere.
        window.text("pw");
        assert_eq!(window.dialog()[2], "│ Password  **                     │");

        let mut window = Window::asked(SMALL, Class::NewServer, NEW_SERVER, |_| {});
        let top = window.dialog();
        assert_eq!(top[1], "│ ssh does not know this server    │");
        assert_eq!(top[3], "│                                 ↓│");
        assert_eq!(top[4], "│ [Accept and Connect]  >Cancel<   │");
        let mut seen = window.inside()[..3].to_vec();
        for _ in 0..40 {
            window.press(KeyCode::PageDown);
            seen.extend_from_slice(&window.inside()[..3]);
        }
        assert!(seen.iter().any(|line| line.contains("SHA256:Wk8zq1mU")));
        assert!(window.dialog()[3].starts_with("│ connect if it ever changes."));
        let (x, y) = window.place(Spot::Button(Answer::Accept));
        window.mouse(MouseEventKind::ScrollUp, (x, y - 1));
        assert!(!window.dialog()[3].starts_with("│ connect if it ever changes."));
        window.press(KeyCode::Home);
        assert_eq!(window.dialog(), top);
        // A larger window has room for all of it.
        window.press(KeyCode::End);
        window.area = USUAL;
        assert!(window.inside()[1].starts_with(" ssh does not know"));
    }

    /// Below the smallest size only Escape does something.
    #[test]
    fn a_window_that_is_too_small_only_cancels() {
        let mut window = Window::asked(
            Rect::new(0, 0, 39, 8),
            Class::Password,
            PASSWORD,
            |question| {
                question.before = vec!["text".into()];
            },
        );
        let screen = window.screen().join("\n");
        assert!(screen.contains("Resize to 40x8"), "{screen}");
        assert!(screen.contains("Escape Cancel"), "{screen}");
        window.press(KeyCode::Enter);
        assert_eq!(window.answer(), None);

        // What is typed before stays, and nothing comes to it.
        window.area = USUAL;
        window.text("ab");
        window.area = Rect::new(0, 0, 39, 8);
        window.text("c d");
        window.input(Input::Text("e".into()));
        window.key(KeyCode::Char('u'), KeyModifiers::CONTROL);
        window.press(KeyCode::Backspace);
        let mut pasted = window.vault().secret().unwrap();
        assert!(pasted.push("f"));
        window.input(Input::Secret(Arc::new(pasted)));
        assert_eq!(window.typed(), "ab");
        window.press(KeyCode::Esc);
        assert_eq!(window.answer().as_deref(), Some("Cancel"));

        // Nobody is trusted unseen.
        window.area = USUAL;
        window.ask(Class::NewServer, NEW_SERVER, |_| {});
        window.press(KeyCode::Tab);
        assert_eq!(window.focus(), Spot::Button(Answer::Accept));
        window.area = Rect::new(0, 0, 80, 7);
        window.text(" ");
        window.input(Input::Text(" ".into()));
        window.press(KeyCode::Enter);
        assert_eq!(window.answer(), None);
        window.press(KeyCode::Esc);
        assert_eq!(window.answer().as_deref(), Some("Cancel"));
    }

    /// The key that started the login can still be down when a question comes.
    #[test]
    fn a_key_that_is_held_answers_nothing() {
        let hold = |window: &mut Window, code| {
            let kind = KeyEventKind::Repeat;
            let key = KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind);
            window.input(Input::Key(key));
        };
        let mut window = Window::asked(USUAL, Class::Password, PASSWORD, |_| {});
        hold(&mut window, KeyCode::Char('a'));
        for code in [KeyCode::Enter, KeyCode::Esc] {
            hold(&mut window, code);
            assert_eq!(window.answer(), None);
        }
        assert_eq!(window.typed(), "a");
        window.press(KeyCode::Tab);
        hold(&mut window, KeyCode::Char(' '));
        window.press(KeyCode::Enter);
        assert_eq!(window.answer().as_deref(), Some("a true"));
        window.ask(Class::NewServer, NEW_SERVER, |_| {});
        for code in [KeyCode::Char(' '), KeyCode::Enter, KeyCode::Esc] {
            hold(&mut window, code);
            assert_eq!(window.answer(), None);
        }
    }

    /// Whatever the mouse has begun ends when a question comes up, and what
    /// waits for its turn goes on afterwards.
    #[test]
    fn a_question_interrupts_the_mouse_but_not_what_waits() {
        let mut window = Window::new(USUAL);
        let content = window.layout().content();
        let at = (content.x + 1, content.y);
        window.mouse(MouseEventKind::Down(MouseButton::Left), at);
        assert!(window.app.capture.is_some());
        window.ask(Class::Password, PASSWORD, |_| {});
        assert!(window.app.capture.is_none());
        let intent = window.input(Input::Pointer(MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: at.0 + 3,
            row: at.1,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(intent.is_none(), "{intent:?}");
        window.press(KeyCode::Esc);
        assert!(window.app.capture.is_none());

        window.app.menu_press = Some(crate::app::tabs::Row::Pinned);
        window.ask(Class::Password, PASSWORD, |_| {});
        assert!(window.app.menu_press.is_none());
        window.press(KeyCode::Esc);

        window.app.command(Command::OpenUrl, &window.shown.clone());
        window.app.field_submit = Some(window.app.field_generation);
        window.ask(Class::Password, PASSWORD, |_| {});
        let layout = window.layout();
        assert!(window.app.tick(Duration::ZERO, &layout).is_none());
        assert!(window.app.field_submit.is_some());
        window.press(KeyCode::Esc);
        let layout = window.layout();
        window.app.tick(Duration::ZERO, &layout);
        assert!(window.app.field_submit.is_none());
    }

    /// Text of a server can not leave its place in the dialog.
    #[test]
    fn control_characters_do_nothing() {
        let text = "\u{1b}[2J\u{202e}code\u{7}:\tnow";
        let mut window = Window::asked(USUAL, Class::Other, text, |question| {
            question.name = "\u{1b}]0;web1\u{7}".into();
            question.before = vec!["\u{9b}2Jbefore".into()];
        });
        let (buffer, _) = window.draw();
        let is_plain = |cell: &ratatui::buffer::Cell| {
            let mut chars = cell.symbol().chars();
            chars.all(|ch| !ch.is_control() && !crate::text::is_bidi_format(ch))
        };
        assert!(buffer.content.iter().all(is_plain));
        let screen = window.screen().join("\n");
        assert!(
            screen.contains("<U+001B>[2J<U+202E>code<U+0007>:"),
            "{screen}"
        );
        assert!(
            window
                .dialog()
                .iter()
                .all(|line| line.ends_with(['│', '┐', '┘']))
        );
    }

    /// The dialog is on top of whatever is open, and leaves it as it was.
    #[test]
    fn what_is_below_a_question_takes_no_input() {
        let mut window = Window::new(USUAL);
        window.app.command(Command::OpenUrl, &window.shown.clone());
        assert!(matches!(window.app.modal, Some(Modal::OpenRemote(_))));
        window.layout();
        window.text("https://a");
        let below = window.screen();
        let focus = window.app.focus;
        assert_eq!(focus, Some(Control::PathField));
        window.ask(Class::Password, PASSWORD, |_| {});
        assert_eq!(window.app.key_context(), Context::Dialog);
        std::thread::sleep(QUIET);
        window.text("bcd");
        assert_eq!(window.typed(), "bcd");
        window.press(KeyCode::Up);
        // Clicks beside the dialog do nothing.
        let at = (2, 22);
        window.mouse(MouseEventKind::Down(MouseButton::Left), at);
        window.mouse(MouseEventKind::Up(MouseButton::Left), at);
        assert_eq!(window.typed(), "bcd");
        let screen = window.screen();
        assert_eq!(screen[0], below[0], "the tab strip is still drawn");
        assert!(screen.join("").contains("Password"));
        window.press(KeyCode::Esc);
        assert_eq!(window.app.focus, focus);
        assert_eq!(window.screen(), below);
        let Some(Modal::OpenRemote(dialog)) = &window.app.modal else {
            panic!("the dialog below is gone");
        };
        assert_eq!(dialog.address.text, "https://a");
    }

    /// One question at a time, in the order they came.
    #[test]
    fn questions_wait_for_each_other() {
        let mut window = Window::asked(USUAL, Class::Password, "first's password: ", |_| {});
        let first = window.answers.take();
        window.text("one");
        window.ask(Class::Other, "gone before its turn", |_| {});
        window.is_open.store(false, Ordering::Release);
        window.ask(Class::Password, "second's password: ", |_| {});
        assert!(window.inside()[1].contains("first's"));
        assert_eq!(window.typed(), "one");
        window.press(KeyCode::Enter);
        let (_, reply) = first.unwrap().try_recv().unwrap();
        assert!(matches!(reply, Reply::Text(..)));
        drop(reply);
        assert!(window.inside()[1].contains("second's"));
        assert_eq!(window.typed(), "");
        assert_eq!(window.app.focus, None);
        // `ssh` stops waiting while the user types.
        window.text("two");
        window.is_open.store(false, Ordering::Release);
        window.app.poll_settings(None);
        assert!(window.app.question().is_none());
        assert_eq!(window.app.focus, Some(Control::Content));
        assert!(window.vault().is_wiped());
    }

    /// Clicks act when the button goes up where it went down.
    #[test]
    fn the_mouse_answers() {
        let mut window = Window::asked(USUAL, Class::Password, PASSWORD, |_| {});
        window.text("pw");
        let (ok, cancel) = (Spot::Button(Answer::Ok), Spot::Button(Answer::Cancel));
        let down = MouseEventKind::Down(MouseButton::Left);
        let up = MouseEventKind::Up(MouseButton::Left);
        let (at_ok, at_cancel) = (window.place(ok), window.place(cancel));
        window.mouse(down, at_cancel);
        window.mouse(up, at_ok);
        assert_eq!(window.answer(), None);
        window.click(Spot::Tick);
        window.click(ok);
        assert_eq!(window.answer().as_deref(), Some("pw false"));

        // The second half of a double-click is not for a dialog that came up
        // under the pointer.
        window.app.forget_click();
        // However slow this machine is.
        window.app.click_interval = Duration::from_secs(3600);
        window.mouse(down, at_ok);
        window.mouse(up, at_ok);
        window.ask(Class::Password, PASSWORD, |_| {});
        assert_eq!(window.place(ok), at_ok);
        window.mouse(down, at_ok);
        window.mouse(up, at_ok);
        assert_eq!(window.answer(), None);
        window.click(ok);
        assert_eq!(window.answer().as_deref(), Some(" true"));

        // Nor is the one that closed a dialog for the next.
        window.ask(Class::Password, PASSWORD, |_| {});
        let first = window.answers.take();
        window.ask(Class::Password, PASSWORD, |_| {});
        window.click(cancel);
        assert!(first.unwrap().try_recv().is_ok());
        window.mouse(down, at_cancel);
        window.mouse(up, at_cancel);
        assert_eq!(window.answer(), None);
        assert!(window.app.question().is_some());
    }

    /// A paste for the answer comes from the locked memory. One that began
    /// before the question goes where it was made.
    #[test]
    fn a_paste_goes_to_the_answer() {
        let mut window = Window::asked(USUAL, Class::Password, PASSWORD, |_| {});
        assert!(window.vault().question().is_some());
        let secret = |window: &Window, text: &str| {
            let mut secret = window.vault().secret().unwrap();
            assert!(secret.push(text));
            Input::Secret(Arc::new(secret))
        };
        window.text("a");
        window.press(KeyCode::Tab);
        let paste = secret(&window, "bc d");
        window.input(paste);
        assert_eq!(window.typed(), "abc d");
        assert_eq!(window.focus(), Spot::Field);
        // It is on its way to a file, and nothing is to read it.
        let cancel = Cancellation::default();
        window.input(Input::PasteStarted(cancel.clone()));
        assert!(cancel.is_cancelled());
        let spool = Arc::new(crate::spool::Spool::temporary());
        assert!(window.input(Input::Paste(spool.clone())).is_none());
        assert_eq!(window.typed(), "abc d");
        window.press(KeyCode::Esc);
        assert!(window.vault().question().is_none());

        // A question without a field takes none.
        window.ask(Class::NewServer, NEW_SERVER, |_| {});
        let paste = secret(&window, "secret");
        window.input(paste);
        window.press(KeyCode::Esc);
        assert_eq!(window.answer().as_deref(), Some("Cancel"));
        // The question closed while the paste was on its way.
        let paste = secret(&window, "secret");
        assert!(window.input(paste).is_none());
        assert!(window.vault().is_wiped());

        window.input(Input::PasteStarted(Cancellation::default()));
        window.ask(Class::Password, PASSWORD, |_| {});
        let intent = window.input(Input::Paste(spool));
        assert!(
            matches!(&intent, Some(Intent::Editor(Action::ForTab(_, action)))
                if matches!(**action, Action::Paste(_))),
            "{intent:?}"
        );
        assert_eq!(window.typed(), "");
    }

    /// The document behind the dialog is not laid out again for it.
    #[test]
    fn the_document_stays_where_it_is() {
        let mut window = Window::new(USUAL);
        let before = window.layout();
        window.ask(Class::Password, PASSWORD, |_| {});
        let asked = window.layout();
        assert_eq!(asked.content(), before.content());
        assert_ne!(asked.generation, before.generation);
        assert_eq!(
            asked.surface().document_generation,
            asked.document_generation
        );
        assert!(asked.surface().overlay.is_none());
        assert_eq!(asked.document_generation, before.document_generation);
        assert!(
            window
                .screen()
                .iter()
                .any(|line| line.contains("text below"))
        );
    }
}
