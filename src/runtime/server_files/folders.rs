//! Folders of a server: how they are opened, and the panel that shows them.

use super::{dropped::SECOND, *};

impl Program {
    /// The lines of the folder panel, without the blanks at their ends: the
    /// heading, the action buttons, and the tree or what stands in its place.
    fn panel(&self) -> Vec<String> {
        let lines = self.lines();
        let is_rule = |line: &String| line.starts_with("──");
        let mut parts = lines.split(is_rule).filter(|part| part.len() > 3);
        let rows = parts.next().unwrap_or_default().iter();
        let rows = rows.map(|line| line.split(['│', '‹']).next().unwrap().trim_end().to_owned());
        let mut rows: Vec<_> = rows.collect();
        while rows.last().is_some_and(String::is_empty) {
            rows.pop();
        }
        rows
    }

    /// Wait for these rows in the tree.
    #[track_caller]
    fn sees_tree(&self, expected: &[&str]) {
        self.until(&format!("{expected:?} are not there"), |_| {
            self.panel().get(2..).is_some_and(|rows| rows == expected)
        });
    }

    /// Click on the row with this name in the tree, twice for `times` 2.
    #[track_caller]
    fn click_row(&mut self, name: &str, times: usize) {
        // The next click is no part of this one.
        thread::sleep(crate::input::CLICK_INTERVAL);
        let lines = self.lines();
        let is_it = |line: &String| {
            let row = line.split(['│', '‹']).next().unwrap().trim_end();
            row.trim_start().trim_start_matches(['>', '-', 'v']).trim() == name
        };
        let y = lines.iter().skip(2).position(is_it);
        let y = y.unwrap_or_else(|| panic!("no {name}:\n{}", self.screen())) + 2;
        let x = lines[y].find(name.chars().next().unwrap()).unwrap();
        let place = (u16::try_from(x).unwrap(), u16::try_from(y).unwrap());
        for _ in 0..times {
            self.mouse(MouseEventKind::Down(MouseButton::Left), place);
            self.mouse(MouseEventKind::Up(MouseButton::Left), place);
        }
    }

    /// The program ends by itself.
    #[track_caller]
    fn has_ended(&self) {
        let end = deadline();
        while !self.thread.as_ref().unwrap().is_finished() {
            assert!(Instant::now() < end, "it goes on:\n{}", self.screen());
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// Open a folder of the server in a session of its own.
    #[track_caller]
    fn open_site(&mut self, desk: &Desk) {
        self.address(&format!("ssh://web1{}/site", desk.remote.home()));
        self.press(KeyCode::Enter);
        self.has_closed();
        self.sees(" in a new Session on web1");
    }

    /// The label of the session button, which is not there below a dialog.
    #[track_caller]
    fn session(&self) -> String {
        self.sees(" [Tabs]");
        let first = self.lines().remove(0);
        let end = first.find(" [Tabs]").unwrap() - 1;
        // It can have the focus.
        let start = first[..end].rfind(['[', '>']).unwrap();
        first[start + 1..end].to_owned()
    }

    /// Open Remote, with this address in its field.
    #[track_caller]
    fn address(&mut self, text: &str) {
        self.command(Command::OpenUrl);
        self.sees("Open Remote");
        // From a session on a server the dialog shows its files.
        if self.screen().contains("[Change]") {
            self.click("[Change]");
            self.sees("Address");
        }
        self.write(text);
        assert_eq!(self.row("Address"), self.words(text));
    }
}

/// C1: Open Folder in both steps of Open Remote, and an address that names a
/// folder. Each time the folder comes into a new session.
#[test]
fn open_folder_in_open_remote() {
    let Some(desk) = Desk::new() else { return };
    let site = desk.remote.path("site");
    fs::create_dir_all(site.join("logs")).unwrap();
    desk.remote.write("notes.txt", b"one\n");
    let home = desk.remote.home();
    let at = |path: &str| format!("ssh://web1{home}{path}");
    let mut ede = desk.start();

    // Step 1: Open and Open Folder with the address of a folder.
    ede.address(&at("/site"));
    ede.press(KeyCode::Enter);
    ede.sees("Opened site in a new Session on web1");
    ede.has_closed();
    assert_eq!(ede.session(), "site @ web1");
    ede.address(&at("/site/"));
    ede.click("[Open Folder]");
    ede.sees("Opened site (2) in a new Session on web1");
    assert_eq!(ede.session(), "site (2) @ web1");

    // No path is the home folder, and that is said before.
    for (button, name) in [("[Open]", "rt"), ("[Open Folder]", "rt (2)")] {
        ede.address("ssh://web1");
        let expected = "No path given: opens your home folder on web1.";
        assert_eq!(ede.first_line(), expected);
        ede.click(button);
        ede.sees(&format!("Opened {name} in a new Session on web1"));
        ede.has_closed();
        assert_eq!(ede.session(), format!("{name} @ web1"));
    }

    // What is no folder is refused, and the dialog stays.
    for (path, expected) in [
        (&*at("/notes.txt"), "Open notes.txt on web1: Not a folder"),
        (&at("/missing"), "Open missing on web1: No such file"),
        (
            "https://example.com/",
            "Only an ssh:// address can name a folder.",
        ),
        ("web1", "Must be ssh://, http:// or https://."),
    ] {
        ede.address(path);
        ede.click("[Open Folder]");
        ede.until(expected, |_| ede.first_line() == expected);
        ede.press(KeyCode::Esc);
        ede.has_closed();
    }

    // Without an address the selected server shows its files.
    ede.address("");
    ede.click("[Open Folder]");
    ede.sees("[Change]");
    ede.until("no list", |_| ede.files() == ["> site/", "notes.txt"]);
    // The button is where the last one was, and this is no double-click.
    thread::sleep(crate::input::CLICK_INTERVAL);
    ede.click("[Open Folder]");
    ede.sees("Opened site (3) in a new Session on web1");
    ede.has_closed();

    // Step 2 with a path that is typed, and with a file that is selected.
    ede.command(Command::OpenUrl);
    ede.until("no list", |_| {
        ede.has_dialog() && ede.row("Path") == "HOME/"
    });
    ede.write("site/logs");
    assert_eq!(ede.row("Path"), "HOME/site/logs");
    ede.click("[Open Folder]");
    ede.sees("Opened logs in a new Session on web1");
    ede.has_closed();
    ede.command(Command::OpenUrl);
    ede.until("no list", |_| ede.has_dialog() && ede.files().len() == 2);
    ede.press(KeyCode::Down);
    assert_eq!(ede.row("Path"), "HOME/notes.txt");
    ede.click("[Open Folder]");
    ede.sees("Opened rt (3) in a new Session on web1");
    ede.has_closed();
}

/// C15 and C10: the panel shows the server's folder as one of this computer,
/// under the name of the session, and follows what others change.
#[test]
fn the_panel_shows_a_folder_of_a_server() {
    let Some(desk) = Desk::new() else { return };
    let site = desk.remote.path("site");
    fs::create_dir_all(site.join("logs/old")).unwrap();
    desk.remote.write("site/README.md", b"# site\n");
    desk.remote.write("site/logs/today", b"quiet\n");
    std::os::unix::fs::symlink("nowhere", site.join("broken")).unwrap();
    for size in [WIDE, NARROW] {
        let mut ede = desk.start_in(size);
        ede.open_site(&desk);
        ede.sees_tree(&["> logs", "- broken →", "- README.md"]);
        let panel = ede.panel();
        let name = if size == WIDE {
            "site @ web1  "
        } else {
            "site (2) @…"
        };
        assert!(
            panel[0].starts_with(name) && panel[0].ends_with(" [⚙]"),
            "{}",
            panel[0]
        );
        assert!(panel[1].starts_with("[+File] [+Dir]"), "{}", panel[1]);

        ede.click_row("logs", 2);
        ede.sees_tree(&[
            "v logs",
            "  > old",
            "  - today",
            "- broken →",
            "- README.md",
        ]);
        ede.click_row("today", 2);
        ede.sees("1 quiet");
        // The same file once more is the same tab.
        ede.click_row("README.md", 2);
        ede.sees("1 # site");
        ede.click_row("today", 2);
        ede.sees("1 quiet");
        assert_eq!(ede.lines()[0].matches("today").count(), 1);
        ede.click_row("broken →", 1);
        ede.sees("Cannot read link target: No such file");
        ede.command(Command::RefreshFolderPanel);

        let began = Instant::now();
        desk.remote.write("site/logs/tomorrow", b"");
        fs::rename(site.join("README.md"), site.join("notes.md")).unwrap();
        let rows = [
            "v logs",
            "  > old",
            "  - today",
            "  - tomorrow",
            "- broken →",
            "- notes.md",
        ];
        ede.sees_tree(&rows);
        let took = began.elapsed();
        assert!(took < 6 * SECOND || cfg!(target_os = "macos"), "{took:?}");
        fs::remove_file(site.join("logs/tomorrow")).unwrap();
        fs::rename(site.join("notes.md"), site.join("README.md")).unwrap();
    }
}

/// C8: without a connection the tree stays as it was. A folder that was not
/// listed yet waits, and all that is expanded is listed again afterwards.
#[test]
fn the_panel_waits_for_the_connection() {
    let Some(desk) = Desk::new() else { return };
    for folder in ["site/a", "site/b/c"] {
        fs::create_dir_all(desk.remote.path(folder)).unwrap();
    }
    desk.remote.write("site/a/one", b"");
    desk.remote.write("site/b/two", b"");
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["> a", "> b"]);
    ede.click_row("a", 2);
    ede.sees_tree(&["v a", "  - one", "> b"]);
    ede.lose(&desk);
    ede.sees("site … (reconnecting) [⚙]");
    assert_eq!(ede.panel()[2..], ["v a", "  - one", "> b"]);

    ede.click_row("b", 2);
    ede.sees_tree(&["v a", "  - one", "v b", "  Waiting for web1…"]);
    ede.command(Command::RefreshFolderPanel);
    ede.sees("Not connected to web1");
    desk.remote.write("site/a/new", b"");
    // A try goes on since the click.
    ede.tries_later();
    desk.remote.server.come_back();
    ede.connections.pass(ede.hold().next_try());
    ede.sees_tree(&["v a", "  - new", "  - one", "v b", "  > c", "  - two"]);
    assert!(ede.panel()[0].starts_with("site @ web1   "));
}

/// C4 and C13: a session that was saved asks before it connects, and then shows
/// the folders that were expanded. An opened folder that is gone can come back.
#[test]
fn the_panel_of_a_saved_session_asks_first() {
    let Some(desk) = Desk::new() else { return };
    let site = desk.remote.path("site");
    fs::create_dir_all(site.join("logs/old")).unwrap();
    desk.remote.write("site/logs/old/file", b"");
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["> logs"]);
    ede.click_row("logs", 2);
    ede.click_row("old", 2);
    let tree = ["v logs", "  v old", "    - file"];
    ede.sees_tree(&tree);
    // What the panel shows is saved at the end at the latest.
    ede.keys.send(Input::Command(Command::Quit)).unwrap();
    ede.has_ended();

    let mut ede = desk.start();
    ede.command(Command::Sessions);
    ede.sees("site @ web1");
    ede.click("site @ web1");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees_tree(&["Not connected to web1", "[Retry]"]);
    ede.command(Command::NewFolderFile);
    ede.sees("Warning: Not connected to web1");
    assert_eq!(desk.remote.server.logins(), 2, "one is the test's own");
    ede.click("[Retry]");
    ede.sees_tree(&tree);

    let away = desk.remote.path("away");
    fs::rename(&site, &away).unwrap();
    ede.command(Command::RefreshFolderPanel);
    ede.until("not gone", |_| {
        ede.panel()[2].starts_with("Folder not found")
    });
    fs::rename(&away, &site).unwrap();
    ede.click("[Retry]");
    ede.sees_tree(&tree);
}
