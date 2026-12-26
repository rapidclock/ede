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
}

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
            "                                                      [Open] [Cancel]",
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
        ede.until("the hosts were not read", |_| !ede.screen().contains("Reading"));
        let lines = ede.dialog();
        let pad = if is_padded { " " } else { "" };
        assert!(lines[1].starts_with(&format!("{pad}Pick an SSH")), "{lines:?}");
        assert!(lines[2].starts_with(&format!("{pad}> web1 ")), "{lines:?}");
        assert!(lines[2].ends_with("ede target"), "{lines:?}");
        assert!(ede.lines().iter().any(|line| line.contains("[Open] [Cancel]")));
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
    let expected = " No SSH servers yet. Add one in Settings > SSH, or type an address b…";
    assert_eq!(ede.dialog()[2], expected);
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
            "ssh://web1",
            "No path given. Opening a server folder comes in a later version.",
        ),
        (
            "ssh://web1/~/notes.txt",
            "An address needs the full path from the top of the server, not ~.",
        ),
        ("ssh:///x", "Not an ssh:// address: no server name"),
        ("ssh://web1:0/x", "Not an ssh:// address: the port must be 1 to 65535"),
        ("ftp://web1/x", "Must be ssh://, http:// or https://."),
        ("web1", "Must be ssh://, http:// or https://."),
        ("", "Must be ssh://, http:// or https://."),
    ] {
        ede.replace(text);
        ede.press(KeyCode::Enter);
        assert_eq!(ede.first_line(), expected, "{text}");
        assert_eq!(ede.row("Address"), text);
    }
    // The next letter takes the error away.
    ede.write("https://example.com/notes.md");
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
            " Server web1  ACCOUNT                           [Change]",
            " Path   HOME/",
            " [Up]                                                 [Open] [Cancel]",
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
        ("nothing/at/all", "nothing: Entry does not exist"),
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

/// C2 and C18: a login that is given up, one that fails and one that asks.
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
    // Escape is about the login first, then about the dialog.
    ede.press(KeyCode::Esc);
    assert!(ede.first_line().starts_with("Pick an SSH server"));
    assert_eq!(ede.selected(), "silent");
    ede.press(KeyCode::Down);
    ede.press(KeyCode::Enter);
    ede.sees("Connection refused");
    assert_eq!(ede.selected(), "closed");
    let expected = "Could not reach closed: ssh: connect to host 127.0.0.1";
    assert!(ede.first_line().starts_with(expected));
    assert!(ede.status().ends_with("Connection refused"));
    // A letter takes the error away.
    ede.write("x");
    assert!(ede.first_line().starts_with("Pick an SSH server"));
    ede.press(KeyCode::Esc);
    ede.has_closed();
    assert!(!ede.screen().contains('@'));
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

/// C18: Save As in a server's Session writes on that server.
#[test]
fn save_as_on_a_server() {
    let Some(desk) = Desk::new() else { return };
    let notes = desk.remote.write("notes.txt", b"one\n");
    desk.remote.write("other.txt", b"other\n");
    fs::create_dir(desk.remote.path("site")).unwrap();
    let mut ede = desk.start();
    ede.command(Command::OpenUrl);
    ede.sees("web1");
    ede.write(&format!("ssh://web1{}", notes.display()));
    ede.press(KeyCode::Enter);
    ede.sees("Opened notes.txt in a new Session on web1");
    ede.write("more ");
    ede.command(Command::SaveAs);
    ede.sees("other.txt");
    println!("{}", ede.screen());
    ede.write("copy.txt");
    println!("{}", ede.screen());
    ede.press(KeyCode::Enter);
    ede.has_closed();
    println!("{}", ede.screen());
    ede.command(Command::SaveAs);
    ede.sees("other.txt");
    ede.write("other.txt");
    ede.press(KeyCode::Enter);
    thread::sleep(Duration::from_millis(500));
    println!("{}", ede.screen());
    ede.press(KeyCode::Esc);
    ede.press(KeyCode::Esc);
    ede.command(Command::SaveCopy);
    thread::sleep(Duration::from_millis(500));
    println!("{}", ede.screen());
    ede.press(KeyCode::Esc);
    ede.command(Command::Open);
    thread::sleep(Duration::from_millis(500));
    println!("{}", ede.screen());
    println!("{:?}", desk.remote.names());
}
