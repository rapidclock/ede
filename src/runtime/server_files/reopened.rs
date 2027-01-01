//! ede is started again: its sessions on servers wait for the user.

use super::{dropped::SECOND, *};
use ratatui::style::Modifier;

/// Two more servers, both on the address of `web1`.
fn more_targets(desk: &Desk) {
    let port = desk.remote.server.port();
    let key = desk.remote.server.key();
    let known = desk.remote.fixture.home.join("known");
    let target = |name| {
        format!(
            "[[ssh.targets]]\nname = \"{name}\"\nhost = \"127.0.0.1\"\nport = {port}\n\n\
             [ssh.targets.options]\nIdentityFile = \"{key}\"\nIdentitiesOnly = \"yes\"\n\
             IdentityAgent = \"none\"\nUserKnownHostsFile = \"{}\"\n\n",
            known.display()
        )
    };
    desk.configure(&(target("web2") + HTTP));
}

impl Program {
    /// Quit, when nothing is unsaved.
    #[track_caller]
    pub(super) fn quits(self) {
        self.keys.send(Input::Command(Command::Quit)).unwrap();
        self.has_ended();
    }

    /// Whether the text at the first place that has `text` is dimmed.
    #[track_caller]
    pub(super) fn is_dim(&self, text: &str) -> bool {
        let (x, y) = self.place(text);
        let shown = lock(&self.shown);
        shown.buffer[(x, y)].modifier.contains(Modifier::DIM)
    }

    /// Select the session with this name in the Sessions pane, and show it.
    #[track_caller]
    pub(super) fn goes_to(&mut self, session: &str) {
        self.command(Command::Sessions);
        self.until(session, |_| {
            self.has_dialog() && self.dialog().iter().any(|line| line.contains(session))
        });
        self.click(&format!("  {session}"));
        self.press(KeyCode::Enter);
        self.has_closed();
        self.sees("Not connected to web");
    }

    /// What the window shows between the first two lines and the last one, without
    /// its blank lines.
    pub(super) fn page(&self) -> Vec<String> {
        let lines = self.lines();
        let end = lines.len() - 2;
        let lines = lines[2..end].iter().map(|line| {
            let line = line.rsplit(['│', '‹']).next().unwrap();
            self.words(line.trim())
        });
        lines.filter(|line| !line.is_empty()).collect()
    }

    /// The rows of the Sessions pane.
    pub(super) fn sessions(&self) -> Vec<String> {
        let dialog = self.dialog();
        let rows = dialog[1..].iter().take_while(|line| !line.is_empty());
        rows.cloned().collect()
    }
}

/// C1 to C3: three sessions on two servers wait, and each one needs its own
/// Reconnect.
#[test]
fn each_session_waits_for_its_own_reconnect() {
    let Some(desk) = Desk::new() else { return };
    more_targets(&desk);
    fs::create_dir_all(desk.remote.path("site/logs")).unwrap();
    desk.remote.write("notes.txt", b"notes\n");
    desk.remote.write("more.txt", b"more\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.command(Command::New);
    ede.write("draft");
    ede.sees("Scratch checkpoint retained");
    let (address, answer) = page();
    ede.address(&address);
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("1 page");
    answer.join().unwrap();
    ede.open_site(&desk);
    ede.sees_tree(&["> logs"]);
    ede.address(&format!("ssh://web2{}/more.txt", desk.remote.home()));
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("1 more");
    ede.quits();

    let logins = desk.remote.server.logins();
    let mut ede = desk.start();
    ede.command(Command::Sessions);
    ede.sees("site @ web1");
    let button = |name: &str| format!("  {name:<41}not connected   [Reconnect]");
    let site = "  site @ web1  HOME/site";
    let sessions = ede.sessions();
    assert_eq!(sessions[0], "> default");
    assert_eq!(sessions[1], button("Session 1 @ web1"));
    assert!(sessions[2].starts_with(site), "{sessions:?}");
    assert!(sessions[2].contains("  not connected  "), "{sessions:?}");
    assert!(sessions[2].ends_with("[Reconnect]"), "{sessions:?}");
    assert_eq!(sessions[3], button("Session 3 @ web2"));
    assert!(!ede.is_dim("default") && ede.is_dim("Session 1 @ web1"));
    assert!(ede.is_dim("site @ web1") && ede.is_dim("Session 3 @ web2"));
    ede.press(KeyCode::Esc);
    ede.has_closed();

    // The page: whatever the tab is, and whatever is typed.
    ede.goes_to("Session 1 @ web1");
    let page = ["Not connected to web1.", "[Reconnect]", "3 Tabs"];
    assert_eq!(ede.page(), page);
    let names = ["notes.txt", "Untitled 1", "page.txt"];
    assert!(
        names.iter().all(|name| ede.is_dim(name)),
        "{}",
        ede.screen()
    );
    for _ in names {
        ede.command(Command::NextTab);
        assert_eq!(ede.page(), page);
        ede.write("text");
        for command in [Command::Paste, Command::Undo, Command::SelectAll] {
            ede.command(command);
            assert_eq!(ede.page(), page);
        }
        for command in [Command::Save, Command::Find, Command::New] {
            ede.command(command);
            assert_eq!(ede.page(), page);
            let status = ede.status();
            let expected = "Not connected to web1. Use Reconnect.";
            assert!(status.contains(expected), "{command:?}: {status}");
            ede.press(KeyCode::Right);
        }
    }
    ede.command(Command::Tabs);
    ede.sees("page.txt · active");
    // The selected one is highlighted.
    assert!(ede.is_dim("notes.txt") && ede.is_dim("Untitled 1"));
    ede.press(KeyCode::Esc);
    ede.has_closed();

    // The server hears nothing of all this, for as long as it takes.
    ede.connections.pass(30 * SECOND);
    assert_eq!(desk.remote.server.logins(), logins);

    // From the pane, for the session that is not on screen.
    ede.command(Command::Sessions);
    ede.sees("site @ web1");
    let (_, y) = ede.place("site @ web1");
    let x = ede.place("[Reconnect]").0;
    ede.mouse(MouseEventKind::Down(MouseButton::Left), (x, y));
    ede.mouse(MouseEventKind::Up(MouseButton::Left), (x, y));
    ede.until("not connected", |_| ede.sessions()[2].trim_end() == site);
    let sessions = ede.sessions();
    assert!(
        sessions[1].starts_with("> Session 1 @ web1"),
        "{sessions:?}"
    );
    assert!(sessions[1].contains("not connected"), "{sessions:?}");
    assert!(sessions[3].contains("not connected"), "{sessions:?}");
    ede.sees("Reconnected site @ web1");
    assert_eq!(desk.remote.server.logins(), logins + 1);
    ede.press(KeyCode::Esc);
    ede.has_closed();
    assert_eq!(ede.page(), page);

    // The one on screen: the connection is there already.
    let served = fs::read_to_string(desk.remote.path("../served")).unwrap();
    ede.press(KeyCode::Enter);
    ede.sees("1 page");
    ede.sees("Reconnected Session 1 @ web1");
    ede.sees("[Session 1 @ web1] ");
    assert!(
        names.iter().all(|name| !ede.is_dim(name)),
        "{}",
        ede.screen()
    );
    ede.command(Command::NextTab);
    ede.sees("1 notes");
    ede.command(Command::NextTab);
    ede.sees("1 draft");
    assert_eq!(desk.remote.server.logins(), logins + 1);
    let now = fs::read_to_string(desk.remote.path("../served")).unwrap();
    assert_eq!(served, now, "another ssh");

    // The other server, by the command.
    ede.goes_to("Session 3 @ web2");
    let page = ["Not connected to web2.", "[Reconnect]", "1 Tab"];
    assert_eq!(ede.page(), page);
    assert_eq!(desk.remote.server.logins(), logins + 1);
    // Open Remote logs in to list files, and only for that. Nobody could see a
    // page from the web here.
    ede.command(Command::OpenUrl);
    ede.sees("more.txt");
    assert_eq!(desk.remote.server.logins(), logins + 2);
    ede.press(KeyCode::Esc);
    ede.has_closed();
    ede.address("http://127.0.0.1:9/page");
    ede.press(KeyCode::Enter);
    ede.sees("Not connected to web2. Use Reconnect.");
    assert!(ede.has_dialog());
    ede.press(KeyCode::Esc);
    ede.has_closed();
    assert_eq!(ede.page(), page);
    ede.command(Command::ReconnectServer);
    ede.sees("1 more");
    ede.sees("Reconnected Session 3 @ web2");
}

/// C2: the page and the panel of a session with a folder, and the page in a small
/// window.
#[test]
fn a_session_with_a_folder_waits() {
    let Some(desk) = Desk::new() else { return };
    fs::create_dir_all(desk.remote.path("site/logs")).unwrap();
    desk.remote.write("site/notes.txt", b"notes\n");
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["> logs", "- notes.txt"]);
    ede.click_row("notes.txt", 2);
    ede.sees("1 notes");
    ede.quits();

    let logins = desk.remote.server.logins();
    let mut ede = desk.start();
    ede.goes_to("site @ web1");
    ede.sees_tree(&["Not connected"]);
    let page = [
        "Not connected to web1.",
        "[Reconnect]",
        "1 Tab · folder HOME/site",
    ];
    assert_eq!(ede.page(), page);
    assert!(ede.is_dim("Not connected"));
    ede.command(Command::RefreshFolderPanel);
    ede.sees_tree(&["> logs", "- notes.txt"]);
    ede.sees("1 notes");
    assert_eq!(desk.remote.server.logins(), logins + 1);
    drop(ede);

    let mut ede = desk.start_in(SMALL);
    ede.goes_to("site @ web1");
    let page = ede.page();
    assert_eq!(page[..2], ["Not connected to web1.", "[Reconnect]"]);
    ede.click("[Reconnect]");
    ede.sees("1 notes");
}

/// C3 and C4: a login that fails keeps the page, with its reason, and nothing is
/// tried again without the user.
#[test]
fn a_reconnect_that_fails_keeps_the_page() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"notes\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.quits();

    let logins = desk.remote.server.logins();
    let mut ede = desk.start();
    ede.goes_to("Session 1 @ web1");
    desk.remote.server.go();
    ede.connections.pass(Duration::ZERO);
    ede.press(KeyCode::Enter);
    ede.sees("Could not reach web1");
    let page = ede.page();
    assert_eq!(page[..2], ["Not connected to web1.", "[Reconnect]"]);
    assert!(page[2].starts_with("Could not reach web1"), "{page:?}");
    assert_eq!(page.last().unwrap(), "1 Tab");
    ede.sees("[Session 1 @ web1 (not connected)] ");
    let changes = ede.connections.changes();
    for _ in 0..120 {
        ede.connections.pass(30 * SECOND);
    }
    thread::sleep(Duration::from_millis(300));
    assert_eq!(ede.connections.changes(), changes);
    assert_eq!(ede.page(), page);
    // The user cancels a login: the page has that, too.
    desk.remote.server.come_back();
    fs::write(desk.remote.fixture.home.join("known"), "").unwrap();
    ede.click("[Reconnect]");
    ede.sees("The authenticity of host");
    ede.press(KeyCode::Esc);
    ede.sees("cancelled");
    assert_eq!(ede.page()[..2], page[..2]);
    ede.press(KeyCode::Enter);
    ede.sees("The authenticity of host");
    ede.click("[Accept and Connect]");
    ede.sees("1 notes");
    ede.sees("Reconnected Session 1 @ web1");
    assert_eq!(desk.remote.server.logins(), logins + 1);
}

/// C5: what needs no server is done without one.
#[test]
fn a_waiting_session_can_be_renamed_and_closed() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"notes\n");
    desk.remote.write("more.txt", b"more\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.address(&format!("ssh://web1{}/more.txt", desk.remote.home()));
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("1 more");
    ede.quits();

    let logins = desk.remote.server.logins();
    desk.remote.server.go();
    let mut ede = desk.start();
    let first = "Session 1 @ web1";
    ede.goes_to(first);
    ede.command(Command::TogglePinTab);
    ede.command(Command::Sessions);
    ede.sees("[Rename]");
    ede.click("[Rename]");
    ede.command(Command::SelectAll);
    ede.write("renamed");
    ede.press(KeyCode::Enter);
    ede.sees("[renamed @ web1 (not connected)] ");
    for left in ["1 Tab", "0 Tabs"] {
        ede.command(Command::CloseTab);
        ede.sees(&format!("{left}  "));
    }
    ede.command(Command::Sessions);
    ede.sees("[Close Session]");
    ede.click("[Close Session]");
    ede.sees("Close renamed @ web1");
    ede.click("[Confirm]");
    ede.has_closed();
    ede.command(Command::Sessions);
    ede.sees("> default");
    assert_eq!(ede.sessions(), ["> default"]);
    assert_eq!(desk.remote.server.logins(), logins);
    assert!(ede.connections.changes() <= 1, "a login was tried");
}

/// Enter is the button of the page, also for a session without tabs.
#[test]
fn enter_connects_a_session_without_tabs() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.command(Command::CloseTab);
    ede.sees("No open tabs");
    ede.quits();

    let mut ede = desk.start();
    ede.goes_to("Session 1 @ web1");
    ede.press(KeyCode::Enter);
    ede.sees("Reconnected Session 1 @ web1");
    assert!(!ede.has_dialog(), "{}", ede.screen());
}
