//! The dialogs for the files of a server, by the real event loop, with a real
//! server and without a terminal.

use super::*;
use crate::{
    app::Modal,
    command::Command,
    ssh::{connections::Connections, files::tests::Remote},
    stream::Startup,
    test_support::{FailsAt, deadline},
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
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
    /// Whether the document can not take keys yet.
    is_loading: bool,
    /// Whether the servers of the ssh config are still to come in Open Remote.
    is_listing: bool,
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
        shown.is_loading = app.screen.loading;
        shown.is_listing = match &app.modal {
            Some(Modal::OpenRemote(dialog)) => !dialog.is_read,
            _ => false,
        };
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
    /// What goes wrong with ede's profile.
    faults: Arc<FailsAt>,
}

impl Desk {
    fn new() -> Option<Self> {
        // The program that serves the files notes its number, so that a test
        // can stop it for a while.
        Some(Self::with(Remote::with_home("echo $$ >../served")?))
    }

    /// Let the program that serves the files wait, or go on.
    fn signal(&self, signal: Signal) {
        let note = self.remote.path("../served");
        let process = fs::read_to_string(note).unwrap().trim().parse().unwrap();
        kill(Pid::from_raw(process), signal).unwrap();
    }

    fn with(remote: Remote) -> Self {
        let desk = Self {
            remote,
            // The path of a Mac's own folder for this is longer than the field
            // that shows it.
            root: tempfile::tempdir_in("/tmp").unwrap(),
            faults: Arc::default(),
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

    /// Write the user's ssh config.
    fn has_hosts(&self, text: &str) {
        fs::write(self.remote.fixture.home.join(".ssh/config"), text).unwrap();
    }

    /// The folder that ede is started in.
    fn here(&self) -> PathBuf {
        self.root.path().join("here").canonicalize().unwrap()
    }

    fn start(&self) -> Program {
        self.start_in(WIDE)
    }

    fn start_in(&self, size: (u16, u16)) -> Program {
        self.launch(size, |_| Vec::new())
    }

    /// Start with what `change` puts into the startup. It returns the addresses
    /// over HTTP(S).
    fn launch(
        &self,
        size: (u16, u16),
        change: impl FnOnce(&mut Startup) -> Vec<String>,
    ) -> Program {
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
        let mut startup = Startup::default();
        let urls = change(&mut startup);
        let root = self.root.path().to_owned();
        let faults = self.faults.clone();
        let ssh = self.remote.ssh.clone();
        let connections = Connections::new(ssh.clone());
        let seen = connections.clone();
        let run = move || {
            let startup = Startup {
                connections: Some(connections.clone()),
                ..startup
            };
            let recovery = crate::recovery::Options {
                root: root.join("state"),
                reserve_bytes: 0,
                faults: Some(faults),
                ..Default::default()
            };
            let folder = WorkingFolder::default();
            let mut editor =
                Editor::new(here.clone(), startup, recovery, None, None, folder).unwrap();
            let picker = crate::picker::Picker::new().unwrap();
            let mut app = AppState::new();
            app.set_launch_directory(here);
            app.startup_urls = urls;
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
            for worker in [editor.shutdown(), picker.shutdown()].into_iter().flatten() {
                worker.join().unwrap();
            }
            result.unwrap();
        };
        let program = Program {
            connections: seen,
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
        // The settings are read, and an editor is there that takes commands.
        program.until("no settings", |screen| {
            screen.contains("User config") || screen.contains("Settings error")
        });
        program.has_loaded();
        program
    }
}

/// ede as it runs, seen from its window.
struct Program {
    /// Those of the program. Their clock is for the tests of drops.
    connections: Connections,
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

    fn dialog_or_none(&self) -> Option<Vec<String>> {
        self.has_dialog().then(|| self.dialog())
    }

    fn words(&self, line: &str) -> String {
        let mut line = line.to_owned();
        for (text, word) in &self.words {
            // What stands at the other end of the line keeps its place.
            let width = text.chars().count();
            line = line.replace(&format!("{text}  "), &format!("{word:<width$}  "));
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
        let end = dialog
            .iter()
            .position(|line| line.starts_with('─') && line != &dialog[0]);
        let files = dialog[2..end.unwrap()].iter();
        let files = files.map(|line| line.trim().to_owned());
        files.filter(|line| !line.is_empty()).collect()
    }

    /// The name of the selected line.
    fn selected(&self) -> String {
        let row = self.row("> ");
        row.split("  ").next().unwrap().to_owned()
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

    /// The cell after the start of this text.
    #[track_caller]
    fn place(&self, text: &str) -> (u16, u16) {
        let lines = self.lines();
        let mut places = lines.iter().enumerate().filter_map(|(y, line)| {
            let at = line.find(text)?;
            Some((line[..at].chars().count() as u16 + 1, y as u16))
        });
        let place = places.next();
        place.unwrap_or_else(|| panic!("no {text:?} on screen:\n{}", self.screen()))
    }

    #[track_caller]
    fn mouse(&mut self, kind: MouseEventKind, (column, row): (u16, u16)) {
        self.give(Input::Pointer(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
    }

    #[track_caller]
    fn click(&mut self, text: &str) {
        let place = self.place(text);
        self.mouse(MouseEventKind::Down(MouseButton::Left), place);
        self.mouse(MouseEventKind::Up(MouseButton::Left), place);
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

    /// Wait until the document takes keys. Its text is there a moment before.
    #[track_caller]
    fn has_loaded(&self) {
        self.until("still loading", |_| !lock(&self.shown).is_loading);
    }
}

mod dropped;
mod folders;
mod following;
mod kept;
mod reopened;
mod save_all;
mod search;

/// C18: step 1, as it is drawn, and what the keys do in it.
#[test]
fn open_remote_lists_the_servers() {
    let Some(desk) = Desk::new() else { return };
    desk.has_hosts(
        "Host db-staging\n    HostName 10.0.4.17\n    User deploy\n    Port 2222\n\
         Host web1\n    HostName hidden.example.com\nHost backup\n",
    );
    let mut ede = desk.start();
    ede.command(Command::OpenUrl);
    ede.sees("db-staging");
    let wide = ede.dialog();
    assert_eq!(
        wide,
        [
            " Open Remote ─────────────────────────────────────────────────────────",
            " Pick an SSH server, or type an ssh:// or http(s):// address below",
            " > web1         ADDRESS · also in ssh config       ede target",
            "   db-staging   deploy@10.0.4.17:2222                      ssh config",
            "   backup                                                  ssh config",
        ]
        .into_iter()
        .chain([""; 11])
        .chain([
            "──────────────────────────────────────────────────────────────────────",
            " Address",
            "                                        [Open] [Open Folder] [Cancel]",
            "──────────────────────────────────────────────────────────────────────",
        ])
        .collect::<Vec<_>>()
    );
    // The list has the focus, and its selection can not leave it.
    ede.press(KeyCode::Up);
    assert_eq!(ede.selected(), "web1");
    for _ in 0..4 {
        ede.press(KeyCode::Down);
    }
    assert_eq!(ede.selected(), "backup");
    ede.press(KeyCode::Up);
    assert_eq!(ede.selected(), "db-staging");
    // Text that is typed goes to the address, and keeps its first letter.
    ede.write("ssh");
    assert_eq!(ede.row("Address"), "ssh");
    ede.press(KeyCode::Down);
    assert_eq!(ede.selected(), "db-staging");
    ede.press(KeyCode::Esc);
    ede.has_closed();

    for (size, is_padded) in [(NARROW, true), (SMALL, false)] {
        ede.resize(size);
        ede.command(Command::OpenUrl);
        ede.until("the hosts were not read", |_| {
            !ede.screen().contains("Reading")
        });
        let lines = ede.dialog();
        let pad = if is_padded { " " } else { "" };
        assert!(
            lines[1].starts_with(&format!("{pad}Pick an SSH")),
            "{lines:?}"
        );
        assert!(lines[2].starts_with(&format!("{pad}> web1 ")), "{lines:?}");
        assert!(lines[2].ends_with("ede target"), "{lines:?}");
        assert!(
            ede.lines()
                .iter()
                .any(|line| line.contains("[Open] [Open Folder] [Cancel]"))
        );
        assert_eq!(ede.row("Address"), "");
        ede.press(KeyCode::Esc);
        ede.has_closed();
    }
}

/// C18: without a server the list says so, and the address has the focus.
#[test]
fn open_remote_without_servers_asks_for_an_address() {
    let Some(desk) = Desk::new() else { return };
    fs::write(desk.root.path().join("config/config.toml"), "").unwrap();
    let mut ede = desk.start();
    ede.command(Command::OpenUrl);
    ede.sees("No SSH servers yet.");
    let expected = [
        " No SSH servers yet. Add one in Settings > SSH, or type an address",
        " below.",
    ];
    assert_eq!(ede.dialog()[2..4], expected);
    ede.write("x");
    assert_eq!(ede.row("Address"), "x");
}

/// C18: every kind of text in the Address field.
#[test]
fn open_remote_takes_an_address() {
    let Some(desk) = Desk::new() else { return };
    let notes = desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    ede.command(Command::OpenUrl);
    ede.sees("web1");
    for (text, expected) in [
        (
            "ssh://web1/~/notes.txt",
            "An address needs the full path from the top of the server, not ~.",
        ),
        ("ssh:///x", "Not an ssh:// address: no server name"),
        (
            "ssh://web1:0/x",
            "Not an ssh:// address: the port must be 1 to 65535",
        ),
        ("ftp://web1/x", "Must be ssh://, http:// or https://."),
        ("web1", "Must be ssh://, http:// or https://."),
        ("", "Must be ssh://, http:// or https://."),
    ] {
        ede.replace(text);
        ede.press(KeyCode::Enter);
        assert_eq!(ede.first_line(), expected, "{text}");
        assert_eq!(ede.row("Address"), text);
    }
    ede.replace("ssh://nobody");
    let expected = "No path given: opens your home folder on nobody.";
    assert_eq!(ede.first_line(), expected);
    // The next letter takes the error away.
    ede.replace("https://example.com/notes.md");
    assert!(ede.first_line().starts_with("Pick an SSH server"));
    ede.sees("Opens read-only.");
    ede.replace(&format!("ssh://web1{}", notes.display()));
    assert!(!ede.screen().contains("Opens read-only."));
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("Opened notes.txt in a new Session on web1");
    ede.sees("1 one");
}

/// C18: HTTP(S) can be turned off. SSH needs no switch.
#[test]
fn open_remote_with_http_turned_off() {
    let Some(desk) = Desk::new() else { return };
    let notes = desk.remote.write("notes.txt", b"one\n");
    desk.configure("[remote]\nenabled = false\n");
    let mut ede = desk.start();
    ede.command(Command::OpenUrl);
    ede.sees("web1");
    ede.write("https://example.com/notes.md");
    ede.press(KeyCode::Enter);
    let expected = "HTTP(S) is turned off. Turn it on in Settings > Remote > HTTP.";
    assert_eq!(ede.first_line(), expected);
    ede.replace(&format!("ssh://web1{}", notes.display()));
    ede.press(KeyCode::Enter);
    ede.sees("Opened notes.txt in a new Session on web1");
}

/// C1, C2 and C18: from the list of servers to a saved file, by keys.
#[test]
fn open_remote_opens_a_file_that_is_saved_there() {
    let Some(desk) = Desk::new() else { return };
    let notes = desk.remote.write("notes.txt", b"one\n");
    fs::create_dir(desk.remote.path("site")).unwrap();
    let page = desk.remote.write("site/index.html", b"<p>\n");
    let mut ede = desk.start();
    ede.command(Command::OpenUrl);
    ede.sees("web1");
    ede.press(KeyCode::Enter);
    ede.sees("[Change]");
    ede.sees("notes.txt");
    let dialog = ede.dialog();
    assert_eq!(
        dialog[..5],
        [
            " Open Remote ─────────────────────────────────────────────────────────",
            "",
            " > site/",
            "   notes.txt",
            "",
        ]
    );
    let end = dialog.len() - 5;
    assert_eq!(
        dialog[end..end + 4],
        [
            "──────────────────────────────────────────────────────────────────────",
            " Server web1  ACCOUNT                                        [Change]",
            " Path   HOME/",
            " [Up]                                   [Open] [Open Folder] [Cancel]",
        ]
    );
    ede.press(KeyCode::Down);
    assert_eq!(ede.row("Path"), "HOME/notes.txt");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("Opened notes.txt in a new Session on web1");
    ede.sees("[Session 1 @ web1]");
    ede.write("more ");
    ede.command(Command::Save);
    ede.sees("Saved notes.txt to web1");
    assert_eq!(fs::read(&notes).unwrap(), b"more one\n");

    // The session has its server already, so the list of servers is left out.
    ede.command(Command::OpenUrl);
    ede.sees("[Change]");
    ede.sees("notes.txt");
    assert_eq!(ede.row("Path"), "HOME/");
    ede.press(KeyCode::Up);
    assert_eq!(ede.selected(), "site/");
    ede.press(KeyCode::Enter);
    ede.sees("index.html");
    assert_eq!(ede.row("Path"), "HOME/site/");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("Opened index.html from web1");
    ede.write("x");
    ede.command(Command::Save);
    ede.sees("Saved index.html to web1");
    assert_eq!(fs::read(&page).unwrap(), b"x<p>\n");
    // Now it starts beside the file on screen.
    ede.command(Command::OpenUrl);
    ede.sees("[Change]");
    ede.until("not in site", |_| ede.row("Path") == "HOME/site/");
    ede.press(KeyCode::Esc);
    ede.has_closed();
    assert_eq!(desk.remote.names(), ["notes.txt", "site"]);
}

/// C18: what can be typed as a Path, and what is told about it.
#[test]
fn a_path_on_a_server() {
    let Some(desk) = Desk::new() else { return };
    fs::create_dir_all(desk.remote.path("site/data")).unwrap();
    desk.remote.write("site/data/a.txt", b"a\n");
    desk.remote.write("top.txt", b"top\n");
    let mut ede = desk.start();
    ede.command(Command::OpenUrl);
    ede.sees("web1");
    ede.press(KeyCode::Enter);
    ede.sees("top.txt");
    ede.press(KeyCode::Tab);
    for (text, path, listed) in [
        ("site/", "HOME/site/", vec!["> data/"]),
        ("data", "HOME/site/data/", vec!["> a.txt"]),
        ("..", "HOME/site/data/../", vec!["> data/"]),
        ("~", "HOME/", vec!["> site/", "top.txt"]),
        ("~/site/data", "HOME/site/data/", vec!["> a.txt"]),
    ] {
        ede.replace(text);
        ede.press(KeyCode::Enter);
        ede.until(&format!("{text} was not opened"), |_| {
            ede.row("Path") == path && ede.files() == listed
        });
    }
    for (text, expected) in [
        ("~/missing.txt", "missing.txt: Entry does not exist"),
        ("nothing/at/all", "nothing: No such file"),
    ] {
        ede.replace(text);
        ede.press(KeyCode::Enter);
        ede.until(&format!("{text}: nothing was told"), |_| {
            ede.first_line() == expected
        });
    }
    ede.replace("~/top.txt");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("Opened top.txt in a new Session on web1");
}

/// C18: [Change] goes back to the list of servers.
#[test]
fn change_goes_back_to_the_servers() {
    let Some(desk) = Desk::new() else { return };
    let other = desk.remote.write("other.txt", b"one\n");
    desk.has_hosts("Host aaa\n    HostName a.example.com\n");
    let mut ede = desk.start();
    ede.command(Command::OpenUrl);
    ede.sees("web1");
    ede.press(KeyCode::Enter);
    ede.sees("[Change]");
    ede.click("[Change]");
    ede.sees("ede target");
    assert_eq!(ede.head().0, "Open Remote");
    ede.until("web1 is not selected", |_| ede.selected() == "web1");
    // The hosts of the ssh config come later than the targets.
    ede.sees("aaa");
    ede.click("aaa");
    assert_eq!(ede.selected(), "aaa");
    ede.click("web1");
    ede.click("[Open]");
    ede.sees("[Change]");
    ede.sees("other.txt");
    ede.click("other.txt");
    ede.click("[Open]");
    ede.has_closed();
    ede.sees("Opened other.txt in a new Session on web1");
    // Also from a session on that server.
    ede.command(Command::OpenUrl);
    ede.sees("[Change]");
    ede.click("[Change]");
    ede.until("web1 is not selected", |_| ede.selected() == "web1");
    ede.write(&format!("ssh://web1{}", other.display()));
    ede.press(KeyCode::Enter);
    ede.has_closed();
}

/// C18: a session on a server starts with the files there. An address that is
/// typed as the Path is one, and not a file with a strange name.
#[test]
fn an_address_can_be_typed_as_the_path() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    desk.remote.write("other.txt", b"two\n");
    fs::create_dir(desk.remote.path("site")).unwrap();
    desk.configure("[remote]\nenabled = false\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.command(Command::TabDetails);
    ede.sees("notes.txt on web1");
    ede.press(KeyCode::Esc);
    ede.has_closed();

    let path = |ede: &mut Program, text: &str| {
        ede.command(Command::OpenUrl);
        ede.sees("[Change]");
        ede.sees("other.txt");
        ede.press(KeyCode::Tab);
        ede.replace(text);
    };
    let home = desk.remote.home().to_owned();
    // Nothing is looked for under that name while it is typed.
    path(&mut ede, "missing/other.txt");
    ede.sees("No such file");
    ede.replace(&format!("ssh://web1{home}/other.txt"));
    let has_error = |ede: &Program| ede.screen().contains("No such file");
    ede.until("still an error", |screen| !screen.contains("No such file"));
    thread::sleep(Duration::from_millis(300));
    assert!(!has_error(&ede), "{}", ede.screen());
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("Opened other.txt from web1");
    path(&mut ede, "HTTPS://example.com/a.md");
    ede.press(KeyCode::Enter);
    let expected = "HTTP(S) is turned off. Turn it on in Settings > Remote > HTTP.";
    ede.sees(expected);
    assert_eq!(ede.row("Address"), "HTTPS://example.com/a.md");
    ede.press(KeyCode::Esc);
    path(&mut ede, "ssh://");
    ede.press(KeyCode::Enter);
    ede.sees("Not an ssh:// address: no server name");
    ede.press(KeyCode::Esc);
    path(&mut ede, &format!("ssh://web1{home}/site"));
    ede.click("[Open Folder]");
    ede.has_closed();
    ede.sees("site @ web1");
}

/// C2 and C18: a login that is given up, and one that fails.
#[test]
fn a_login_for_the_dialog() {
    let Some(desk) = Desk::new() else { return };
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = |listener: &std::net::TcpListener| listener.local_addr().unwrap().port();
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_port = port(&closed);
    drop(closed);
    desk.configure(&format!(
        "[[ssh.targets]]\nname = \"silent\"\nhost = \"127.0.0.1\"\nport = {silent}\n\n\
         [[ssh.targets]]\nname = \"closed\"\nhost = \"127.0.0.1\"\nport = {closed_port}\n",
        silent = port(&silent),
    ));
    desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    ede.command(Command::OpenUrl);
    ede.sees("silent");
    ede.press(KeyCode::Down);
    ede.press(KeyCode::Enter);
    ede.sees("Connecting to silent…");
    silent.set_nonblocking(true).unwrap();
    let client = || {
        let until = deadline();
        loop {
            match silent.accept() {
                Ok((client, _)) => break client,
                Err(error) => assert!(Instant::now() < until, "{error}"),
            }
            thread::sleep(Duration::from_millis(5));
        }
    };
    let ends = |mut client: std::net::TcpStream| {
        client.set_nonblocking(false).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        std::io::Read::read_to_end(&mut client, &mut Vec::new()).expect("ssh goes on");
    };
    // Escape is about the login first, then about the dialog.
    let first = client();
    ede.press(KeyCode::Esc);
    ends(first);
    assert!(ede.first_line().starts_with("Pick an SSH server"));
    assert_eq!(ede.selected(), "silent");
    // So is another choice: the login was for something else.
    for address in [false, true] {
        if address {
            ede.replace("ssh://silent/notes.txt");
        }
        ede.press(KeyCode::Enter);
        ede.sees("Connecting to silent…");
        ede.press(KeyCode::Left);
        ede.sees("Connecting to silent…");
        let next = client();
        if address {
            ede.write("x");
            assert_eq!(ede.row("Address"), "ssh://silent/notes.txxt");
            ede.press(KeyCode::BackTab);
        } else {
            ede.press(KeyCode::Up);
            assert_eq!(ede.selected(), "web1");
            ede.press(KeyCode::Down);
        }
        ends(next);
        assert!(ede.first_line().starts_with("Pick an SSH server"));
    }
    ede.press(KeyCode::Down);
    ede.press(KeyCode::Enter);
    ede.sees("Connection refused");
    let expected = "Could not reach closed: ssh: connect to host 127.0.0.1";
    assert!(ede.first_line().starts_with(expected));
    // All of it is there, above the list.
    assert!(ede.dialog()[2].ends_with("Connection refused"));
    assert_eq!(ede.selected(), "closed");
    // The list still is where it is seen.
    ede.click("silent ");
    assert_eq!(ede.selected(), "silent");
    // A letter takes the error away.
    ede.write("x");
    assert!(ede.first_line().starts_with("Pick an SSH server"));
    ede.press(KeyCode::Esc);
    ede.has_closed();
    assert!(!ede.screen().contains('@'));
}

/// C2 and C18: the dialog stays until the file of an address is found, so that
/// what is typed meanwhile never goes into it.
#[test]
fn an_address_whose_file_is_looked_for() {
    let Some(desk) = Desk::new() else { return };
    let notes = desk.remote.write("notes.txt", b"one\n");
    nix::unistd::mkfifo(&desk.remote.path("pipe"), nix::sys::stat::Mode::S_IRWXU).unwrap();
    let address = |name: &str| format!("ssh://web1{}", desk.remote.path(name).display());
    let own = desk.remote.server.connections();
    let mut ede = desk.start();
    ede.command(Command::OpenUrl);
    ede.sees("web1");
    for (name, expected) in [
        ("missing.txt", "Open missing.txt on web1: No such file"),
        ("pipe", "Open pipe on web1: Cannot open this file type"),
    ] {
        ede.replace(&address(name));
        ede.press(KeyCode::Enter);
        ede.until("nothing was told", |_| {
            ede.first_line().starts_with(expected)
        });
        assert_eq!(ede.row("Address"), format!("ssh://web1HOME/{name}"));
    }
    // The login goes on, as another address of the server is likely next.
    assert_eq!(desk.remote.server.connections(), own + 1);
    ede.replace(&address("notes.txt"));
    desk.signal(Signal::SIGSTOP);
    ede.press(KeyCode::Enter);
    ede.sees("Opening notes.txt from web1…");
    ede.write("x");
    assert!(ede.first_line().starts_with("Pick an SSH server"));
    assert_eq!(ede.row("Address"), "ssh://web1HOME/notes.txtx");
    desk.signal(Signal::SIGCONT);
    ede.press(KeyCode::Enter);
    ede.until("nothing was told", |_| {
        ede.first_line() == "Open notes.txtx on web1: No such file"
    });
    ede.press(KeyCode::Esc);
    ede.has_closed();
    assert!(!ede.screen().contains("@ web1"));
    // Nothing needs the login any more.
    ede.until("still connected", |_| {
        desk.remote.server.connections() == own
    });
    assert_eq!(fs::read(&notes).unwrap(), b"one\n");
}

/// A connection that the dialog made is lost: the window tells that.
#[test]
fn a_connection_of_the_dialog_that_is_lost() {
    let Some(desk) = Desk::new() else { return };
    let notes = desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    ede.command(Command::OpenUrl);
    ede.sees("web1");
    ede.write(&format!("ssh://web1{}", notes.display()));
    ede.press(KeyCode::Enter);
    // This text would take the place of the one about the loss.
    ede.sees("Opened notes.txt in a new Session on web1");
    ede.has_loaded();
    // It stays away, as the message about the way back takes this one's place.
    desk.remote.server.go();
    ede.sees("Connection to web1 lost");
}

/// C18: a list that takes its time, and what can be done meanwhile.
#[test]
fn a_list_that_is_slow() {
    let Some(desk) = Desk::new() else { return };
    fs::create_dir(desk.remote.path("site")).unwrap();
    desk.remote.write("site/a.txt", b"a\n");
    desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    ede.command(Command::OpenUrl);
    ede.sees("web1");
    ede.press(KeyCode::Enter);
    ede.sees("notes.txt");
    desk.signal(Signal::SIGSTOP);
    ede.press(KeyCode::Enter);
    ede.sees("Reading…");
    assert_eq!(ede.files(), ["Reading…"]);
    // A button that is held while the list comes still works.
    let place = ede.place("[Change]");
    ede.mouse(MouseEventKind::Down(MouseButton::Left), place);
    desk.signal(Signal::SIGCONT);
    ede.sees("a.txt");
    assert_eq!(ede.row("Path"), "HOME/site/");
    ede.mouse(MouseEventKind::Up(MouseButton::Left), place);
    ede.sees("ede target");
    // And the dialog closes while it waits.
    ede.press(KeyCode::Enter);
    ede.sees("notes.txt");
    desk.signal(Signal::SIGSTOP);
    ede.press(KeyCode::Enter);
    ede.sees("Reading…");
    ede.press(KeyCode::Esc);
    ede.has_closed();
    desk.signal(Signal::SIGCONT);
}

/// C18: a folder that can not be read, and one that is gone.
#[test]
fn a_folder_that_is_not_there_any_more() {
    let Some(desk) = Desk::new() else { return };
    let site = desk.remote.path("site");
    fs::create_dir(&site).unwrap();
    desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    ede.command(Command::OpenUrl);
    ede.sees("web1");
    ede.press(KeyCode::Enter);
    ede.sees("notes.txt");
    fs::remove_dir(&site).unwrap();
    ede.press(KeyCode::Enter);
    ede.sees("No such file");
    assert_eq!(ede.first_line(), "No such file — HOME/site");
    // The list that was there stays, and so does the dialog.
    assert_eq!(ede.files(), ["> site/", "notes.txt"]);
    ede.press(KeyCode::Down);
    ede.press(KeyCode::Enter);
    ede.sees("Opened notes.txt in a new Session on web1");
}

/// C18: a folder with more entries than ede lists.
#[test]
fn a_folder_with_very_many_files() {
    let Some(desk) = Desk::new() else { return };
    let many = desk.remote.path("many");
    fs::create_dir(&many).unwrap();
    for number in 0..50_010 {
        fs::File::create(many.join(format!("{number}"))).unwrap();
    }
    fs::write(many.join("wanted.txt"), "one\n").unwrap();
    let mut ede = desk.start();
    ede.command(Command::OpenUrl);
    ede.sees("web1");
    ede.press(KeyCode::Enter);
    ede.sees("many/");
    ede.press(KeyCode::Enter);
    ede.sees("Showing 50,000 entries. Type a name to open another.");
    ede.click("Path ");
    ede.press(KeyCode::End);
    ede.write("wanted.txt");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("Opened wanted.txt in a new Session on web1");
}

/// Open this file by its address, from any session.
#[track_caller]
fn open(ede: &mut Program, desk: &Desk, name: &str) {
    ede.command(Command::OpenUrl);
    ede.until("no dialog", |_| ede.has_dialog());
    if ede.screen().contains("[Change]") {
        ede.click("[Change]");
    }
    ede.sees("ede target");
    ede.write(&format!("ssh://web1{}", desk.remote.path(name).display()));
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees(&format!("Opened {name} in a new Session on web1"));
    ede.has_loaded();
}

/// C18: Save As in a server's session writes on that server.
#[test]
fn save_as_on_a_server() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    desk.remote.write("other.txt", b"other\n");
    fs::create_dir(desk.remote.path("site")).unwrap();
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.write("more ");
    ede.command(Command::SaveAs);
    ede.sees("other.txt");
    let dialog = ede.dialog();
    assert_eq!(
        dialog[..5],
        [
            " Save As (new path) ──────────────────────────────────────────────────",
            "",
            "> site/",
            "  notes.txt",
            "  other.txt",
        ]
    );
    let end = dialog.len() - 4;
    assert_eq!(
        dialog[end..end + 3],
        [
            "Server web1  ACCOUNT",
            "Path   HOME/",
            "[Up]                                                   [Save] [Cancel]",
        ]
    );
    // A name that is there is refused, and nothing is written.
    ede.write("other.txt");
    ede.press(KeyCode::Enter);
    ede.sees("other.txt: Destination exists. Enter a new name");
    assert_eq!(fs::read(desk.remote.path("other.txt")).unwrap(), b"other\n");
    ede.replace("~/site/copy.txt");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("Saved copy.txt to web1");
    let copy = desk.remote.path("site/copy.txt");
    assert_eq!(fs::read(&copy).unwrap(), b"more one\n");
    assert_eq!(fs::read(desk.remote.path("notes.txt")).unwrap(), b"one\n");
    // The tab is that file now.
    ede.write("and ");
    ede.command(Command::Save);
    ede.until("not saved again", |_| {
        fs::read(&copy).unwrap() == b"more and one\n"
    });
    // An untitled tab starts in the home folder.
    ede.command(Command::New);
    ede.write("new");
    ede.command(Command::Save);
    ede.sees("Save As");
    ede.until("not the home folder", |_| ede.row("Path") == "HOME/");
    ede.write("new.txt");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("Saved new.txt to web1");
    assert_eq!(fs::read(desk.remote.path("new.txt")).unwrap(), b"new");
}

/// Quit asks about files of sessions that are not on screen. Each is saved on
/// its own computer, whatever the session on screen is on.
#[test]
fn a_file_of_another_session_is_saved_on_its_computer() {
    let Some(desk) = Desk::new() else { return };
    let far = desk.remote.write("far.txt", b"far\n");
    desk.remote.write("other.txt", b"other\n");
    let near = desk.here().join("near.txt");
    fs::write(&near, "near\n").unwrap();
    let mut ede = desk.start();
    open(&mut ede, &desk, "far.txt");
    ede.write("more ");
    ede.command(Command::Open);
    ede.sees("near.txt");
    ede.replace(&near.display().to_string());
    ede.press(KeyCode::Enter);
    ede.sees("in a new Session on this computer");
    ede.write("more ");
    // Both files change, so that neither can be saved under its name.
    fs::write(&far, "changed far\n").unwrap();
    fs::write(&near, "changed near\n").unwrap();

    // The file on the server, from a session on this computer.
    ede.command(Command::Quit);
    ede.sees("Unsaved changes");
    assert!(
        ede.first_line().ends_with("far.txt on web1"),
        "{}",
        ede.screen()
    );
    ede.click("[Save]");
    ede.sees("changed on web1");
    ede.command(Command::SaveAs);
    ede.sees("other.txt");
    assert_eq!(ede.first_line(), "Save far.txt");
    assert_eq!(ede.row("Server"), "web1  ACCOUNT");
    assert_eq!(ede.row("Path"), "HOME/");
    ede.write("far2.txt");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.until("not saved", |_| desk.remote.path("far2.txt").exists());
    assert_eq!(
        fs::read(desk.remote.path("far2.txt")).unwrap(),
        b"more far\n"
    );

    // The file on this computer, from the session on the server, which came on
    // screen with the conflict. The edits of the first file are in the new one.
    ede.sees("@ web1]");
    ede.sees("Copy saved; original reloaded");
    ede.has_loaded();
    ede.command(Command::Quit);
    ede.sees("Unsaved changes");
    assert!(ede.first_line().ends_with("/near.txt"), "{}", ede.screen());
    ede.click("[Save]");
    ede.sees("Save conflict");
    ede.command(Command::SaveAs);
    ede.sees("Save As (new path)");
    assert_eq!(ede.first_line(), "Save near.txt on this computer");
    assert!(!ede.screen().contains("Server web1"));
    assert_eq!(ede.row("Path"), "HERE/");
    ede.write("near2.txt");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    let near2 = desk.here().join("near2.txt");
    ede.until("not saved", |_| near2.exists());
    assert_eq!(fs::read(&near2).unwrap(), b"more near\n");
    assert!(!desk.remote.names().contains(&"near2.txt".to_owned()));
}

/// C18: a copy goes to this computer and changes nothing about the tab.
#[test]
fn a_copy_on_this_computer() {
    let Some(desk) = Desk::new() else { return };
    let notes = desk.remote.write("notes.txt", b"one\n");
    fs::write(desk.here().join("there.txt"), "there\n").unwrap();
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.write("more ");
    ede.command(Command::SaveCopy);
    ede.sees("there.txt");
    let (title, first) = ede.head();
    assert_eq!(title, "Save Copy to This Computer");
    assert_eq!(first, "On this computer. The Tab stays where it is.");
    assert!(!ede.screen().contains("Server web1"));
    assert_eq!(ede.row("Path"), "HERE/");
    ede.write("there.txt");
    ede.press(KeyCode::Enter);
    ede.sees("there.txt: Destination exists. Enter a new name");
    ede.click("Path ");
    ede.replace("copy.txt");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("Saved a copy of notes.txt to ");
    let copy = desk.here().join("copy.txt");
    assert_eq!(fs::read(&copy).unwrap(), b"more one\n");
    assert_eq!(fs::read(&notes).unwrap(), b"one\n");
    // The tab still is the server's file, with unsaved changes.
    ede.sees("│* notes.txt ×│");
    ede.command(Command::Save);
    ede.sees("Saved notes.txt to web1");
    assert_eq!(fs::read(&notes).unwrap(), b"more one\n");
    assert_eq!(fs::read(&copy).unwrap(), b"more one\n");
}

/// C2 and C18: Open is always about this computer.
#[test]
fn open_in_a_session_on_a_server() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    fs::write(desk.here().join("todo.txt"), "here\n").unwrap();
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.command(Command::FollowFile);
    ede.sees("todo.txt");
    let expected = "On this computer. The file is followed in a new local Session.";
    assert_eq!(ede.first_line(), expected);
    ede.press(KeyCode::Esc);
    ede.has_closed();
    ede.command(Command::Open);
    ede.sees("todo.txt");
    let expected = "On this computer. A file opens in a new local Session.";
    assert_eq!(ede.first_line(), expected);
    assert_eq!(ede.row("Path"), "HERE/");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("Opened todo.txt in a new Session on this computer");
    ede.sees("1 here");
    assert!(!ede.screen().contains("@ web1"));
    // There Save As is about this computer, and there is no copy to make.
    ede.command(Command::SaveAs);
    ede.until("not here", |_| ede.row("Path") == "HERE/");
    ede.press(KeyCode::Esc);
    ede.has_closed();
    ede.command(Command::SaveCopy);
    assert!(!ede.has_dialog(), "{}", ede.screen());
    // From here a file of the server opens in one more session there.
    open(&mut ede, &desk, "notes.txt");
    ede.sees("[Session 3 @ web1]");
}

/// C18: the files of a server in small windows.
#[test]
fn the_files_of_a_server_in_a_small_window() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.resize(NARROW);
    for (command, title, server, buttons) in [
        (
            Command::OpenUrl,
            "Open Remote",
            true,
            "[Open] [Open Folder] [Cancel]",
        ),
        (
            Command::SaveAs,
            "Save As (new path)",
            true,
            "[Save] [Cancel]",
        ),
        (
            Command::SaveCopy,
            "Save Copy to This Computer",
            false,
            "[Save] [Cancel]",
        ),
    ] {
        ede.command(command);
        ede.sees(buttons);
        let place = if server { "HOME/" } else { "HERE/" };
        ede.until("no folder", |_| ede.row("Path") == place);
        assert_eq!(ede.head().0, title);
        let dialog = ede.dialog();
        let has_server = dialog
            .iter()
            .any(|line| line.trim().starts_with("Server web1  ACCOUNT"));
        assert_eq!(has_server, server);
        assert_eq!(
            ede.screen().contains("[Change]"),
            command == Command::OpenUrl
        );
        ede.press(KeyCode::Esc);
        ede.has_closed();
    }
    // Here is only one line for all that can be done.
    ede.resize(SMALL);
    ede.command(Command::OpenUrl);
    ede.sees("> notes.txt");
    let expected = [
        "",
        "> notes.txt",
        "Path   HOME/",
        "[Up]  [Back] [Open] [Dir] [Cancel]",
    ];
    assert_eq!(ede.dialog()[1..5], expected);
    ede.click("[Back]");
    ede.sees("ede target");
    ede.press(KeyCode::Esc);
    ede.command(Command::SaveAs);
    ede.sees("> notes.txt");
    let expected = [
        "",
        "> notes.txt",
        "Path   HOME/",
        "[Up]               [Save] [Cancel]",
    ];
    assert_eq!(ede.dialog()[1..5], expected);
    ede.press(KeyCode::Esc);
    ede.command(Command::SaveCopy);
    ede.sees("[Save]");
    assert_eq!(ede.first_line(), "On this computer. The Tab stays w…");
    ede.press(KeyCode::Esc);

    // The buttons for the pages need their place too.
    for number in 0..300 {
        desk.remote.write(format!("page{number:03}"), b"");
    }
    ede.command(Command::OpenUrl);
    ede.sees("[›]");
    assert_eq!(ede.dialog()[3], "Path   HOME/");
    assert_eq!(ede.dialog()[4], "[Up]    [Back] [›] [Open] [Cancel]");
    ede.click("[›]");
    ede.sees("[‹]");
    // The field shows the end of a long path.
    let path = ede.row("Path");
    assert!(path.ends_with("/page127"), "{path}");
    assert_eq!(ede.dialog()[4], "    [Back] [‹] >›< [Open] [Cancel]");
}

/// C18: a folder of more than one page, and names that are not text.
#[test]
fn a_folder_of_a_server_in_pages() {
    use std::os::unix::ffi::OsStrExt;
    let Some(desk) = Desk::new() else { return };
    for number in 0..300 {
        desk.remote.write(format!("{number:03}.txt"), b"some\n");
    }
    let folder = desk.remote.path("0");
    fs::create_dir(&folder).unwrap();
    let strange = std::ffi::OsStr::from_bytes(b"a\xff\x1b[1m\n.txt");
    if fs::write(folder.join(strange), "strange\n").is_err() {
        return; // A Mac has no such names.
    }
    let mut ede = desk.start();
    ede.command(Command::OpenUrl);
    ede.sees("web1");
    ede.press(KeyCode::Enter);
    ede.sees("000.txt");
    ede.click("Next ›");
    ede.until("no second page", |screen| !screen.contains(" 000.txt"));
    ede.click("‹ Prev");
    ede.sees("000.txt");
    ede.click("0/");
    ede.click("[Open]");
    ede.sees("�");
    assert_eq!(ede.files(), ["> a�<U+001B>[1m<U+000A>.txt"]);
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("1 strange");
    ede.has_loaded();
    ede.write("very ");
    ede.command(Command::Save);
    ede.sees("Saved ");
    assert_eq!(fs::read(folder.join(strange)).unwrap(), b"very strange\n");
}

/// The key of the server had changed and the user's options allow that: the
/// Sessions pane says so.
#[test]
fn a_server_whose_key_changed() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.command(Command::Sessions);
    ede.sees("  default");
    assert!(ede.screen().contains("> Session 1 @ web1  "));
    drop(ede);
    desk.remote.server.replace_host_key();
    let options = format!(
        "IdentityFile = \"{}\"\nIdentitiesOnly = \"yes\"\nIdentityAgent = \"none\"\n\
         UserKnownHostsFile = \"{}\"\nStrictHostKeyChecking = \"no\"\n",
        desk.remote.server.key(),
        desk.remote.fixture.home.join("known").display(),
    );
    desk.configure(&format!(
        "[[ssh.targets]]\nname = \"changed\"\nhost = \"127.0.0.1\"\nport = {}\n\n\
         [ssh.targets.options]\n{options}",
        desk.remote.server.port(),
    ));
    let mut ede = desk.start();
    ede.command(Command::OpenUrl);
    ede.sees("changed");
    ede.write(&format!(
        "ssh://changed{}",
        desk.remote.path("notes.txt").display()
    ));
    ede.press(KeyCode::Enter);
    ede.sees("Opened notes.txt in a new Session on changed");
    ede.command(Command::Sessions);
    ede.sees("  default");
    ede.sees("> Session 2 @ changed (key changed)");
    ede.sees("  Session 1 @ web1  ");
}

/// The File menu has the command everywhere, and says where it is of no use.
#[test]
fn save_copy_in_the_menu() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    let label = "Save Copy to This Computer…";
    let select = |ede: &mut Program| {
        ede.command(Command::Menu);
        ede.sees(label);
        ede.press(KeyCode::Right);
        for _ in 0..30 {
            // The last line names the selected command.
            if ede.dialog().iter().rev().nth(1).unwrap().contains(label) {
                break;
            }
            ede.press(KeyCode::Down);
        }
        ede.dialog().iter().rev().nth(1).unwrap().trim().to_owned()
    };
    assert_eq!(select(&mut ede), format!("{label} (disabled)"));
    ede.press(KeyCode::Enter);
    assert!(!ede.screen().contains("[Save]"));
    let expected = "Save Copy to This Computer is for Sessions on a server. Use Save As here.";
    assert!(ede.status().ends_with(expected));
    ede.press(KeyCode::Esc);
    open(&mut ede, &desk, "notes.txt");
    assert_eq!(select(&mut ede), label);
    ede.press(KeyCode::Enter);
    ede.sees("[Save]");
    assert_eq!(ede.head().0, "Save Copy to This Computer");
}

/// C16: the clipboard belongs to the window, not to a session.
#[test]
fn text_is_copied_between_computers() {
    let Some(desk) = Desk::new() else { return };
    let notes = desk.remote.write("notes.txt", b"there\n");
    let mut ede = desk.start();
    ede.command(Command::New);
    ede.write("here ");
    ede.command(Command::SelectAll);
    ede.command(Command::Copy);
    open(&mut ede, &desk, "notes.txt");
    ede.command(Command::Paste);
    ede.sees("1 here there");
    ede.command(Command::Save);
    ede.sees("Saved notes.txt to web1");
    assert_eq!(fs::read(&notes).unwrap(), b"here there\n");
    ede.command(Command::TogglePinTab);
    ede.command(Command::SelectAll);
    ede.command(Command::Copy);
    ede.command(Command::Sessions);
    ede.sees("  default");
    ede.press(KeyCode::Up);
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("1 here ");
    ede.press(KeyCode::Right);
    ede.command(Command::Paste);
    ede.sees("1 here here there");
}

/// C17: a session whose target is gone from Settings starts no login, and says
/// what to do.
#[test]
fn a_session_whose_target_is_gone() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    drop(ede);
    let logins = desk.remote.server.logins();
    fs::write(desk.root.path().join("config/config.toml"), "").unwrap();
    let mut ede = desk.start();
    ede.sees(">default<");
    ede.command(Command::Sessions);
    ede.sees("Session 1 @ web1");
    ede.press(KeyCode::Down);
    ede.press(KeyCode::Enter);
    ede.sees("Not connected to web1.");
    ede.press(KeyCode::Enter);
    // The whole text is under the button.
    ede.sees("to connect, or close this Session.");
    let expected = "web1 is no longer a target in Settings > SSH. Add it again to connect, or";
    let lines = ede.lines();
    let at = lines.iter().position(|line| line.contains("[Reconnect]"));
    assert!(
        lines[at.unwrap() + 2].contains(expected),
        "{}",
        ede.screen()
    );
    // Open Remote says the same, and another server can be picked.
    ede.command(Command::OpenUrl);
    ede.sees("[Change]");
    ede.until("it does not say why", |_| {
        ede.first_line().starts_with("web1 is no longer a target")
    });
    ede.click("[Change]");
    ede.sees("No SSH servers yet.");
    assert_eq!(desk.remote.server.logins(), logins);
}

/// With an error in the settings ede does not know that `web1` is a target. `ssh` knows
/// another computer of that name. Nothing leads there: not a session, not an address
/// of the command line, and none that is typed.
#[test]
fn with_an_error_in_the_settings_no_name_is_taken_for_another_computer() {
    let Some(desk) = Desk::new() else { return };
    let notes = desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    drop(ede);
    let server = &desk.remote.server;
    desk.has_hosts(&format!(
        "Host web1\n  HostName 127.0.0.1\n  Port {}\n  IdentityFile \"{}\"\n  \
         IdentitiesOnly yes\n  IdentityAgent none\n  UserKnownHostsFile \"{}\"\n",
        server.port(),
        server.key(),
        desk.remote.fixture.home.join("known").display(),
    ));
    let logins = server.logins();
    desk.configure("[editor]\ntab_width = = 4\n");

    let expected = "config.toml has an error, so ede does not know its SSH targets.";
    let address = format!("ssh://web1{}", notes.display());
    let mut ede = desk.launch(WIDE, |startup| {
        startup.on_server = Some(crate::stream::OnServer {
            address: crate::ssh::address::parse(address.as_ref()).unwrap(),
            paths: vec![notes.clone()],
            no_folder: None,
            follows: false,
        });
        Vec::new()
    });
    // The whole text is in a dialog.
    ede.sees("choose Reload in Settings.");
    assert!(ede.screen().contains(expected), "{}", ede.screen());
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.command(Command::OpenUrl);
    ede.sees("Address");
    ede.write(&address);
    ede.press(KeyCode::Enter);
    ede.until("it does not say why", |_| {
        ede.first_line().starts_with(expected)
    });
    ede.press(KeyCode::Esc);
    ede.press(KeyCode::Esc);
    ede.has_closed();
    ede.command(Command::Sessions);
    ede.sees("Session 1 @ web1");
    ede.press(KeyCode::Down);
    ede.press(KeyCode::Enter);
    ede.sees("Not connected to web1.");
    assert!(!ede.screen().contains(expected), "{}", ede.screen());
    ede.press(KeyCode::Enter);
    ede.sees(expected);
    assert_eq!(server.logins(), logins);

    // The file is corrected, and read again.
    desk.configure("");
    ede.command(Command::Settings);
    ede.sees("[Reload]");
    ede.click("[Reload]");
    ede.sees("User config");
    ede.press(KeyCode::Esc);
    ede.has_closed();
    ede.click("[Reconnect]");
    ede.sees("1 one");
    assert_eq!(server.logins(), logins + 1);
}

/// The settings that let ede open what [`page`] serves.
const HTTP: &str = "[remote]\nenabled = true\n[remote.http]\nprotocols = [\"http\"]\n\
                    allowed_domains = [\"127.0.0.1\"]\n";

/// An address over HTTP that answers once, with `page`.
fn page() -> (String, JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/page.txt", listener.local_addr().unwrap());
    let answer = thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut client, _) = listener.accept().unwrap();
        let _ = client.read(&mut [0; 4096]);
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 5\r\n\r\npage\n";
        client.write_all(head.as_bytes()).unwrap();
    });
    (address, answer)
}

/// C2 and C10: an address over HTTP that is typed in a session on a server opens
/// there, and Save As makes it a file of the server.
#[test]
fn a_page_in_a_session_on_a_server() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    desk.configure(HTTP);
    let (address, answer) = page();
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.command(Command::OpenUrl);
    ede.sees("[Change]");
    ede.click("[Change]");
    ede.sees("ede target");
    ede.write(&address);
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("1 page");
    ede.sees("[Session 1 @ web1]");
    answer.join().unwrap();
    ede.command(Command::SaveAs);
    ede.until("not the server", |_| ede.row("Path").starts_with("HOME/"));
    ede.write("~/saved.txt");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("Saved saved.txt to web1");
    // The page had a caret too. The strip tells when the file is there.
    ede.until("not the file", |screen| {
        ede.lines()[0].contains("saved.txt") && screen.contains("Ln 1, Col 1")
    });
    ede.write("my ");
    ede.command(Command::Save);
    ede.sees("Saved saved.txt to web1");
    assert_eq!(
        fs::read(desk.remote.path("saved.txt")).unwrap(),
        b"my page\n"
    );
}

/// C4: a launch with addresses, one of them over HTTP(S).
#[test]
fn a_launch_with_the_files_of_a_server() {
    let Some(desk) = Desk::new() else { return };
    let names = ["one.txt", "two.txt"];
    let paths = names.map(|name| desk.remote.write(name, b"text\n"));
    desk.configure(HTTP);
    let logins = desk.remote.server.logins();
    let (address, answer) = page();
    let ede = desk.launch(WIDE, |startup| {
        let mut all = paths.iter().map(|path| {
            let text = format!("ssh://web1{}", path.display());
            crate::ssh::address::parse(text.as_ref()).unwrap()
        });
        let first = all.next().unwrap();
        startup.on_server = Some(crate::stream::OnServer {
            address: first.clone(),
            paths: paths.to_vec(),
            no_folder: None,
            follows: false,
        });
        vec![address.clone()]
    });
    ede.sees("two.txt");
    ede.sees("page.txt");
    ede.sees("[Session 1 @ web1]");
    ede.sees("1 text");
    answer.join().unwrap();
    assert_eq!(desk.remote.server.logins(), logins + 1);
}
