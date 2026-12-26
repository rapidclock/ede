//! The dialogs for the files of a server, by the real event loop, with a real
//! server and without a terminal.

use super::*;
use crate::{
    command::Command,
    ssh::{connections::Connections, files::tests::Remote},
    stream::Startup,
    test_support::deadline,
};
use crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{backend::TestBackend, buffer::Buffer};
use std::{
    fs,

    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread::{self, JoinHandle},
};

const WIDE: (u16, u16) = (100, 30);
const NARROW: (u16, u16) = (60, 24);
const SMALL: (u16, u16) = (40, 8);

/// What the loop has done so far.
#[derive(Default)]
struct Shown {
    buffer: Buffer,
    overlay: Option<Rect>,
    /// How many inputs were taken.
    taken: usize,
    /// How many of them are done and on screen.
    settled: usize,
}

/// The program's side of the window.
struct Window {
    shown: Arc<Mutex<Shown>>,
    inputs: Receiver<Input>,
    is_over: Arc<AtomicBool>,
    size: (u16, u16),
    started: Instant,
}

fn lock(shown: &Mutex<Shown>) -> MutexGuard<'_, Shown> {
    shown.lock().unwrap_or_else(|lock| lock.into_inner())
}

impl Host for Window {
    fn now(&self) -> Duration {
        self.started.elapsed()
    }

    fn input(&mut self, timeout: Duration) -> io::Result<Option<Input>> {
        // The loop waits this long only when nothing is left to do or to draw.
        if timeout == POLL_INTERVAL {
            let mut shown = lock(&self.shown);
            shown.settled = shown.taken;
        }
        match self.inputs.recv_timeout(timeout) {
            Ok(input) => {
                lock(&self.shown).taken += 1;
                Ok(Some(input))
            }
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                thread::sleep(timeout);
                Ok(None)
            }
        }
    }

    fn draw(&mut self, app: &AppState, layout: &LayoutSnapshot) -> io::Result<()> {
        let backend = TestBackend::new(layout.area.width, layout.area.height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| ui::render(frame, app, layout))
            .unwrap();
        let mut shown = lock(&self.shown);
        shown.buffer = terminal.backend().buffer().clone();
        shown.overlay = layout.overlay;
        Ok(())
    }

    fn area(&self) -> io::Result<Rect> {
        Ok(Rect::new(0, 0, self.size.0, self.size.1))
    }

    fn termination(&self) -> Option<u8> {
        self.is_over.load(Ordering::Acquire).then_some(15)
    }

    fn suspend_requested(&self) -> bool {
        false
    }

    fn continued(&self) -> bool {
        false
    }

    fn suspend(&mut self) -> io::Result<bool> {
        Ok(false)
    }

    fn clear(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A computer with ede's files and settings, and a server it can use.
struct Desk {
    remote: Remote,
    root: tempfile::TempDir,
}

impl Desk {
    fn new() -> Option<Self> {
        Some(Self::with(Remote::with_home("")?))
    }

    fn with(remote: Remote) -> Self {
        let desk = Self {
            remote,
            root: tempfile::tempdir().unwrap(),
        };
        for folder in ["config", "here"] {
            fs::create_dir(desk.root.path().join(folder)).unwrap();
        }
        desk.configure("");
        desk
    }

    /// Settings with the target `web1`, and `more` after it.
    fn configure(&self, more: &str) {
        let server = &self.remote.server;
        let text = format!(
            "[[ssh.targets]]\nname = \"web1\"\nhost = \"127.0.0.1\"\nport = {port}\n\n\
             [ssh.targets.options]\nIdentityFile = \"{key}\"\nIdentitiesOnly = \"yes\"\n\
             IdentityAgent = \"none\"\nUserKnownHostsFile = \"{known}\"\n\n{more}",
            port = server.port(),
            key = server.key(),
            known = self.remote.fixture.home.join("known").display(),
        );
        fs::write(self.root.path().join("config/config.toml"), text).unwrap();
    }

    /// The folder that ede is started in.
    fn here(&self) -> PathBuf {
        self.root.path().join("here").canonicalize().unwrap()
    }

    fn start(&self) -> Program {
        self.start_in(WIDE)
    }

    fn start_in(&self, size: (u16, u16)) -> Program {
        crate::provide_descriptor_headroom();
        let shown = Arc::<Mutex<Shown>>::default();
        let is_over = Arc::<AtomicBool>::default();
        let (keys, inputs) = mpsc::channel();
        let mut window = Window {
            shown: shown.clone(),
            inputs,
            is_over: is_over.clone(),
            size,
            started: Instant::now(),
        };
        let here = self.here();
        let root = self.root.path().to_owned();
        let ssh = self.remote.ssh.clone();
        let run = move || {
            let connections = Connections::new(ssh.clone());
            let startup = Startup {
                connections: Some(connections.clone()),
                ..Startup::default()
            };
            let recovery = crate::recovery::Options {
                root: root.join("state"),
                reserve_bytes: 0,
                ..Default::default()
            };
            let folder = WorkingFolder::default();
            let mut editor =
                Editor::new(here.clone(), startup, recovery, None, None, folder).unwrap();
            let picker = crate::picker::Picker::new().unwrap();
            let mut app = AppState::new();
            app.set_launch_directory(here);
            app.config_location = crate::settings::Location::isolated(root.join("config"));
            app.ssh = Some(ssh);
            app.connections = Some(connections);
            app.settings.startup(&app.config_location);
            let (_, notices) = crate::status::mailbox();
            let result = event_loop_impl(
                &mut window,
                notices,
                Some(&mut editor),
                Some(&picker),
                &mut app,
            );
            for worker in [editor.shutdown(), picker.shutdown()]
                .into_iter()
                .flatten()
            {
                worker.join().unwrap();
            }
            result.unwrap();
        };
        let program = Program {
            keys,
            shown,
            is_over,
            thread: Some(thread::spawn(run)),
            sent: 0,
            words: vec![
                (self.remote.home(), "HOME".into()),
                (self.here().display().to_string(), "HERE".into()),
                (
                    format!(
                        "{}@127.0.0.1:{}",
                        crate::ssh::test_server::user(),
                        self.remote.server.port()
                    ),
                    "ACCOUNT".into(),
                ),
                (
                    format!("127.0.0.1:{}", self.remote.server.port()),
                    "ADDRESS".into(),
                ),
            ],
        };
        program.until("ede did not start", |screen| screen.contains("File"));
        program
    }
}

/// ede as it runs, seen from its window.
struct Program {
    keys: Sender<Input>,
    shown: Arc<Mutex<Shown>>,
    is_over: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    sent: usize,
    /// What differs from run to run, and the word for it in a test.
    words: Vec<(String, String)>,
}

impl Drop for Program {
    fn drop(&mut self) {
        self.is_over.store(true, Ordering::Release);
        let result = self.thread.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

impl Program {
    /// The lines of the window.
    fn lines(&self) -> Vec<String> {
        let shown = lock(&self.shown);
        let area = shown.buffer.area;
        (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| shown.buffer[(x, y)].symbol())
                    .collect()
            })
            .collect()
    }

    fn screen(&self) -> String {
        self.lines().join("\n")
    }

    /// The lines of the dialog without its edges, and without the blanks at
    /// their ends. A line that names a place of this run has the word for it.
    fn dialog(&self) -> Vec<String> {
        let overlay = lock(&self.shown).overlay;
        let overlay = overlay.unwrap_or_else(|| panic!("no dialog:\n{}", self.screen()));
        let lines = &self.lines()[usize::from(overlay.y)..usize::from(overlay.bottom())];
        let inside = lines.iter().map(|line| {
            let line = line.chars().skip(usize::from(overlay.x) + 1);
            line.take(usize::from(overlay.width) - 2)
                .collect::<String>()
        });
        inside.map(|line| self.words(line.trim_end())).collect()
    }

    fn words(&self, line: &str) -> String {
        let mut line = line.to_owned();
        for (text, word) in &self.words {
            line = line.replace(text, word);
        }
        line
    }

    /// The dialog's title and its first line.
    fn head(&self) -> (String, String) {
        let dialog = self.dialog();
        let title = dialog[0].trim_matches(['─', ' ']).to_owned();
        (title, dialog[1].trim().to_owned())
    }

    fn first_line(&self) -> String {
        self.head().1
    }

    /// The line of the dialog that starts with this label.
    fn row(&self, label: &str) -> String {
        let dialog = self.dialog();
        let row = dialog.iter().find(|line| line.trim().starts_with(label));
        let row = row.unwrap_or_else(|| panic!("no {label}:\n{}", self.screen()));
        row.trim().trim_start_matches(label).trim().to_owned()
    }

    /// The names in the list of files, with the selected one's marker.
    fn files(&self) -> Vec<String> {
        let dialog = self.dialog();
        let end = dialog.iter().position(|line| line.starts_with('─') && line != &dialog[0]);
        let files = dialog[2..end.unwrap()].iter();
        let files = files.map(|line| line.trim().to_owned());
        files.filter(|line| !line.is_empty()).collect()
    }

    fn status(&self) -> String {
        let last = self.lines().pop().unwrap();
        last.trim().to_owned()
    }

    #[track_caller]
    fn until(&self, what: &str, is_done: impl Fn(&str) -> bool) {
        let end = deadline();
        while !is_done(&self.screen()) {
            let ended = self.thread.as_ref().is_none_or(JoinHandle::is_finished);
            assert!(!ended && Instant::now() < end, "{what}:\n{}", self.screen());
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// Wait until this text is on screen.
    #[track_caller]
    fn sees(&self, text: &str) {
        self.until(&format!("{text:?} is not there"), |screen| {
            screen.contains(text)
        });
    }

    /// Give the program an input, and wait until all of it is on screen.
    #[track_caller]
    fn give(&mut self, input: Input) {
        self.keys.send(input).unwrap();
        self.sent += 1;
        let (sent, shown) = (self.sent, self.shown.clone());
        self.until("the input was not used", |_| lock(&shown).settled >= sent);
    }

    #[track_caller]
    fn press(&mut self, code: KeyCode) {
        self.give(Input::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    #[track_caller]
    fn write(&mut self, text: &str) {
        for ch in text.chars() {
            self.press(KeyCode::Char(ch));
        }
    }

    #[track_caller]
    fn command(&mut self, command: Command) {
        self.give(Input::Command(command));
    }

    /// Replace what the field with the focus holds.
    #[track_caller]
    fn replace(&mut self, text: &str) {
        self.command(Command::SelectAll);
        self.press(KeyCode::Backspace);
        self.write(text);
    }

    /// Click this text, which is on screen once.
    #[track_caller]
    fn click(&mut self, text: &str) {
        let lines = self.lines();
        let mut places = lines.iter().enumerate().filter_map(|(y, line)| {
            let at = line.find(text)?;
            Some((line[..at].chars().count() as u16 + 1, y as u16))
        });
        let place = places.next();
        let (column, row) =
            place.unwrap_or_else(|| panic!("no {text:?} on screen:\n{}", self.screen()));
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            self.give(Input::Pointer(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }));
        }
    }

    #[track_caller]
    fn resize(&mut self, size: (u16, u16)) {
        self.give(Input::Resize(size.0, size.1));
    }

    fn has_dialog(&self) -> bool {
        lock(&self.shown).overlay.is_some()
    }

    #[track_caller]
    fn has_closed(&self) {
        self.until("the dialog stayed", |_| !self.has_dialog());
    }
}

#[test]
fn look() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    fs::create_dir(desk.remote.path("site")).unwrap();
    let mut ede = desk.start();
    ede.command(Command::OpenUrl);
    println!("{}", ede.screen());
    ede.sees("web1");
    ede.press(KeyCode::Enter);
    ede.sees("Server");
    ede.sees("notes.txt");
    println!("{}\n{:#?}", ede.screen(), ede.dialog());
    ede.press(KeyCode::Down);
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("new Session");
    println!("{}", ede.screen());
    ede.command(Command::OpenUrl);
    ede.sees("notes.txt");
    println!("{}", ede.screen());
}
