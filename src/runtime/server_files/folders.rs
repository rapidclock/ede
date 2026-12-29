//! Folders of a server: how they are opened, and the panel that shows them.

use super::{dropped::SECOND, *};
use crate::{recovery::ServerSaves, ssh::files::Step};
use std::{
    io::{Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
};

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

    /// Wait until this session is on screen: its label is on the button, which is
    /// not there below a dialog. What the status row tells can come before.
    #[track_caller]
    fn is_in(&self, session: &str) {
        // It can have the focus.
        let labels = [format!("[{session}] [Tabs]"), format!(">{session}< [Tabs]")];
        self.until(session, |_| {
            let first = self.lines().remove(0);
            labels.iter().any(|label| first.contains(label))
        });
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
        // A list that arrives ends a click that has begun.
        self.sees("ede target");
        self.until("still reading", |screen| {
            !screen.contains("Reading ~/.ssh/config")
        });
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
    desk.remote.write("site/logs/a.log", b"");
    let home = desk.remote.home();
    let at = |path: &str| format!("ssh://web1{home}{path}");
    let mut ede = desk.start();

    // Step 1: Open and Open Folder with the address of a folder.
    ede.address(&at("/site"));
    ede.press(KeyCode::Enter);
    ede.sees("Opened site in a new Session on web1");
    ede.has_closed();
    ede.is_in("site @ web1");
    ede.address(&at("/site/"));
    ede.click("[Open Folder]");
    ede.sees("Opened site (2) in a new Session on web1");
    ede.is_in("site (2) @ web1");

    // No path is the home folder, and that is said before.
    for (button, name) in [("[Open]", "rt"), ("[Open Folder]", "rt (2)")] {
        ede.address("ssh://web1");
        let expected = "No path given: opens your home folder on web1.";
        assert_eq!(ede.first_line(), expected);
        ede.click(button);
        ede.sees(&format!("Opened {name} in a new Session on web1"));
        ede.has_closed();
        ede.is_in(&format!("{name} @ web1"));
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
    // A list that comes between a press and its release takes the click away.
    ede.until("no list", |_| ede.files().concat().contains("a.log"));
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
    ede.sees("New Scratch");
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

impl Program {
    /// Give the name field this text and send it.
    fn name_it(&mut self, name: &str) {
        let all = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL);
        self.give(Input::Key(all));
        self.write(name);
        self.press(KeyCode::Enter);
    }
}

/// C5, C6, C7 and C15: new entries, another name and Delete, from the panel.
#[test]
fn the_panel_changes_a_folder_of_a_server() {
    let Some(desk) = Desk::new() else { return };
    changes_a_folder(&desk, WIDE);
}

#[test]
fn a_narrow_panel_changes_a_folder_of_a_server() {
    let Some(desk) = Desk::new() else { return };
    changes_a_folder(&desk, NARROW);
}

/// C12: the panel runs no command on the server.
#[test]
fn file_transfer_is_enough_for_the_panel() {
    let options = "Subsystem sftp internal-sftp\nForceCommand internal-sftp\n";
    let Some(remote) = Remote::with(|_| options.into()) else {
        return;
    };
    let desk = Desk::with(remote);
    changes_a_folder(&desk, WIDE);
    // A command would be one more session of the same login.
    let log = desk.remote.server.log();
    let sessions = log.matches("Starting session").count();
    assert_eq!(sessions, desk.remote.server.logins(), "{log}");
}

fn changes_a_folder(desk: &Desk, size: (u16, u16)) {
    let site = desk.remote.path("site");
    fs::create_dir_all(site.join("logs/old")).unwrap();
    fs::create_dir_all(desk.remote.path("outside")).unwrap();
    for file in ["logs/a", "logs/old/b", "logs/old/c", "z"] {
        desk.remote.write(format!("site/{file}"), b"text\n");
    }
    desk.remote.write("outside/kept", b"");
    std::os::unix::fs::symlink("../outside", site.join("way")).unwrap();
    let mut ede = desk.start_in(size);
    ede.open_site(desk);
    ede.sees_tree(&["> logs", "> way →", "- z"]);

    // Something new comes to where the selected entry is.
    ede.click_row("z", 1);
    ede.command(Command::NewFolderFile);
    ede.name_it("logs");
    ede.sees("logs already e");
    ede.name_it("a.txt");
    ede.sees_tree(&["> logs", "> way →", "- a.txt", "- z"]);
    ede.sees("a.txt");
    ede.until("not opened", |_| ede.lines()[0].contains("a.txt"));
    assert_eq!(fs::read(site.join("a.txt")).unwrap(), b"");
    ede.command(Command::FocusFolderPanel);
    ede.click_row("a.txt", 1);
    ede.command(Command::RenameFolderEntry);
    ede.name_it("notes.txt");
    ede.sees_tree(&["> logs", "> way →", "- notes.txt", "- z"]);
    ede.until("does not follow", |_| ede.lines()[0].contains("notes.txt"));
    ede.command(Command::NewFolderDirectory);
    ede.name_it("docs");
    ede.sees_tree(&["v docs", "> logs", "> way →", "- notes.txt", "- z"]);
    assert!(site.join("docs").is_dir() && site.join("notes.txt").is_file());

    // Each kind of entry has its question, and Cancel is the answer that
    // Enter gives.
    for (row, expected) in [
        (
            "logs",
            &[
                "Delete the folder logs with 3 files and 1 folder?",
                "HOME/site/logs",
                "This cannot be undone.",
            ][..],
        ),
        (
            "notes.txt",
            &[
                "Delete the file notes.txt?",
                "HOME/site/notes.txt",
                "This cannot be undone.",
            ],
        ),
        (
            "way →",
            &[
                "Delete the link way?",
                "HOME/site/way",
                "Its target is not touched.",
                "This cannot be undone.",
            ],
        ),
    ] {
        ede.click_row(row, 1);
        ede.command(Command::DeleteFolderEntry);
        ede.sees("[Delete]");
        assert_eq!(ede.head().0, "Delete on web1");
        let text = ede.dialog();
        assert_eq!(&text[1..=expected.len()], expected);
        assert!(ede.screen().contains(">Cancel<"), "{}", ede.screen());
        ede.press(KeyCode::Enter);
        ede.has_closed();
    }
    assert!(site.join("logs/old/b").exists());

    // What is outside of the opened folder is said.
    ede.click_row("way →", 2);
    ede.sees_tree(&[
        "v docs",
        "> logs",
        "v way →",
        "  - kept",
        "- notes.txt",
        "- z",
    ]);
    ede.click_row("kept", 1);
    ede.command(Command::DeleteFolderEntry);
    ede.sees("[Delete]");
    // A long path goes on in the next line.
    let text = ede.dialog()[2..]
        .concat()
        .replace("HOME", &desk.remote.home());
    let kept = desk.remote.path("outside/kept");
    let expected = format!("It is outside site, at {}", kept.display());
    let plain = |text: &str| text.replace(' ', "");
    assert!(plain(&text).starts_with(&plain(&expected)), "{text}");
    ede.click("[Delete]");
    ede.sees("Deleted kept on web1.");
    assert_eq!(
        fs::read_dir(desk.remote.path("outside")).unwrap().count(),
        0
    );

    ede.click_row("logs", 1);
    ede.command(Command::DeleteFolderEntry);
    ede.sees("[Delete]");
    ede.click("[Delete]");
    ede.sees("Deleted logs on web1.");
    ede.sees_tree(&["v docs", "v way →", "- notes.txt", "- z"]);
    assert!(!site.join("logs").exists());

    // A tab with unsaved edits has the second question.
    ede.click_row("notes.txt", 2);
    ede.click_text();
    ede.write("mine");
    ede.sees("1 mine");
    ede.click_row("notes.txt", 1);
    ede.command(Command::DeleteFolderEntry);
    ede.sees("[Delete]");
    ede.click("[Delete]");
    ede.sees("[Delete Anyway]");
    let (title, line) = ede.head();
    assert_eq!(title, "Unsaved edits");
    assert_eq!(line, "Unsaved edits will be lost in 1 file:");
    assert_eq!(ede.dialog()[2], "notes.txt in site");
    ede.click("[Delete Anyway]");
    ede.sees("Deleted notes.txt on web1.");
    ede.sees("1 mine");
    assert_eq!(fs::read_dir(&site).unwrap().count(), 3);
}

/// C2, C8 and C9: nothing is changed without a connection, and what had no
/// answer is told. The window goes on all the while.
#[test]
fn the_panel_says_what_a_lost_connection_leaves() {
    let Some(desk) = Desk::new() else { return };
    let site = desk.remote.path("site");
    fs::create_dir_all(site.join("logs")).unwrap();
    for at in 0..300 {
        desk.remote.write(format!("site/logs/{at}"), b"");
    }
    desk.remote.write("site/notes.txt", b"\n");
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["> logs", "- notes.txt"]);
    ede.click_row("notes.txt", 1);

    // A silent server was not asked for the folder yet. Keys do not wait.
    desk.remote.server.freeze();
    ede.command(Command::NewFolderDirectory);
    ede.name_it("docs");
    let key = Instant::now();
    ede.press(KeyCode::Char('x'));
    assert!(key.elapsed() < SECOND, "{:?}", key.elapsed());
    ede.lose(&desk);
    ede.sees_tree(&["> docs", "Not connected to web1", "> logs", "- notes.txt"]);
    ede.press(KeyCode::Esc);
    let refused = [
        Command::NewFolderFile,
        Command::NewFolderDirectory,
        Command::RenameFolderEntry,
        Command::DeleteFolderEntry,
    ];
    let refuses = |ede: &mut Program| {
        for command in refused {
            ede.command(Command::ToggleFolderPanel);
            ede.command(Command::ToggleFolderPanel);
            ede.command(command);
            ede.sees("Not connected to web1");
            assert!(!ede.has_dialog(), "{command:?}");
            assert_eq!(ede.panel()[2..], ["> logs", "- notes.txt"]);
        }
    };
    refuses(&mut ede);
    desk.remote.server.come_back();
    ede.connections.pass(ede.hold().next_try());
    ede.until("not back", |_| ede.away().is_none());

    // The answer is lost.
    let files = ede.hold().files().unwrap();
    let cut = files.clone();
    files.at_each_step(move |step| {
        if step == Step::Change {
            cut.cut();
        }
        Ok(())
    });
    ede.click_row("notes.txt", 1);
    ede.command(Command::NewFolderDirectory);
    ede.name_it("docs");
    let told = "Connection to web1 lost. ede checks later whether docs was";
    ede.sees(told);
    ede.sees_tree(&["> logs", "- notes.txt"]);
    // That ede waits for the answer is said by this, too.
    thread::sleep(Duration::from_millis(700));
    assert!(ede.screen().contains(told), "{}", ede.screen());
    desk.remote.server.go();
    ede.tries_later();
    desk.remote.server.come_back();
    ede.connections.pass(ede.hold().next_try());
    ede.sees("docs was not created");

    // The connection ends in the middle of a deletion.
    ede.click_row("logs", 1);
    ede.command(Command::DeleteFolderEntry);
    ede.sees("Delete the folder logs with 300 files and 0 folders?");
    let files = ede.hold().files().unwrap();
    let (cut, rounds) = (files.clone(), Mutex::new(0));
    files.at_each_step(move |step| {
        if step == Step::Check {
            let mut rounds = rounds.lock().unwrap();
            *rounds += 1;
            if *rounds == 3 {
                cut.cut();
            }
        }
        Ok(())
    });
    ede.click("[Delete]");
    ede.sees("Delete of logs was cut off after 64 entries. The rest is still on");
    desk.remote.server.go();
    ede.tries_later();
    refuses(&mut ede);
    desk.remote.server.come_back();
    ede.connections.pass(ede.hold().next_try());
    ede.until("not back", |_| ede.away().is_none());
    ede.click_row("logs", 1);
    ede.command(Command::DeleteFolderEntry);
    ede.sees("Delete the folder logs with 236 files and 0 folders?");

    // It ends while the dialog is open.
    desk.remote.server.go();
    ede.tries_later();
    ede.click("[Delete]");
    ede.sees("Not connected to web1");
    ede.has_closed();
    assert_eq!(fs::read_dir(site.join("logs")).unwrap().count(), 236);

    // The user has disconnected it.
    ede.command(Command::DisconnectServer);
    ede.sees("(disconnected)");
    refuses(&mut ede);
    desk.remote.server.come_back();
}

/// A folder that was expanded without a connection, and collapsed again, is
/// listed when it is expanded later.
#[test]
fn a_folder_that_was_collapsed_while_it_waited_is_listed() {
    let Some(desk) = Desk::new() else { return };
    fs::create_dir_all(desk.remote.path("site/b")).unwrap();
    desk.remote.write("site/b/two", b"");
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["> b"]);
    ede.lose(&desk);
    ede.click_row("b", 2);
    ede.sees_tree(&["v b", "  Waiting for web1…"]);
    ede.click_row("b", 2);
    ede.sees_tree(&["> b"]);
    desk.remote.server.come_back();
    ede.sees_after_tries("site @ web1  ");
    ede.click_row("b", 2);
    ede.sees_tree(&["v b", "  - two"]);
}

/// A link leads to another folder than before, as when a new version of a site
/// goes live. Neither of the two folders has changed.
#[test]
fn a_link_that_leads_elsewhere_is_noticed() {
    let Some(desk) = Desk::new() else { return };
    let link = |to: &str, name: &str| {
        let link = desk.remote.path(name);
        let _ = fs::remove_file(&link);
        std::os::unix::fs::symlink(to, link).unwrap();
    };
    for (at, name) in [(1, "old.txt"), (2, "new.txt")] {
        for folder in ["releases", "site/releases"] {
            let folder = format!("{folder}/{at}");
            fs::create_dir_all(desk.remote.path(&folder)).unwrap();
            desk.remote.write(format!("{folder}/{name}"), b"");
            // One that has just changed is listed again anyway.
            let day = Duration::from_secs(2 * 24 * 60 * 60);
            let folder = fs::File::open(desk.remote.path(&folder)).unwrap();
            folder
                .set_modified(std::time::SystemTime::now() - day)
                .unwrap();
        }
    }
    link("releases/1", "site/current");
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["> current →", "> releases"]);
    ede.click_row("current →", 2);
    ede.sees_tree(&["v current →", "  - old.txt", "> releases"]);
    link("releases/2", "site/current");
    ede.sees_tree(&["v current →", "  - new.txt", "> releases"]);

    // The opened folder itself.
    fs::rename(desk.remote.path("site"), desk.remote.path("before")).unwrap();
    link("releases/1", "site");
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["- old.txt"]);
    link("releases/2", "site");
    ede.sees_tree(&["- new.txt"]);
}

/// Save As of a file on a server starts at the server, also when the session on
/// screen has a folder of this computer.
#[test]
fn a_folder_of_this_computer_is_not_for_files_of_a_server() {
    let Some(desk) = Desk::new() else { return };
    let notes = desk.remote.write("notes.txt", b"one\n");
    let project = desk.here().join("project");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("inside.txt"), "").unwrap();
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.write("more ");
    ede.command(Command::Open);
    ede.sees("project/");
    ede.replace(&project.display().to_string());
    // A list that arrives during a click ends that.
    ede.sees("inside.txt");
    ede.click("[Open Folder]");
    ede.has_closed();
    ede.until("not opened", |_| ede.lines()[0].contains("project"));
    fs::write(notes, "changed there\n").unwrap();
    ede.command(Command::Quit);
    ede.sees("Unsaved changes");
    ede.click("[Save]");
    ede.sees("changed on web1");
    ede.command(Command::SaveAs);
    ede.sees("Save As (new path)");
    ede.until("not at the server", |_| ede.row("Path") == "HOME/");
}

impl Program {
    /// Click next to the dialog.
    fn click_beside(&mut self) {
        let place = (99, 20);
        self.mouse(MouseEventKind::Down(MouseButton::Left), place);
        self.mouse(MouseEventKind::Up(MouseButton::Left), place);
    }

    /// Click into the text of the tab.
    fn click_text(&mut self) {
        self.mouse(MouseEventKind::Down(MouseButton::Left), (50, 9));
        self.mouse(MouseEventKind::Up(MouseButton::Left), (50, 9));
    }
}

/// A slow server has not answered yet when the user goes on to write: what is
/// typed goes to the text on screen, before and after the answer.
#[test]
fn a_late_answer_does_not_take_the_keyboard() {
    let Some(desk) = Desk::new() else { return };
    fs::create_dir(desk.remote.path("site")).unwrap();
    desk.remote.write("site/notes.txt", b"");
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["- notes.txt"]);
    ede.click_row("notes.txt", 2);
    ede.sees("Opened notes.txt from web1");
    ede.sees("Ln 1, Col 1 ");
    let mut text = "1 ".to_owned();
    for (command, name, tree) in [
        (
            Command::NewFolderDirectory,
            "docs",
            &["v docs", "- notes.txt"][..],
        ),
        (
            Command::NewFolderFile,
            "a.txt",
            &["v docs", "- a.txt", "- notes.txt"],
        ),
        (
            Command::RenameFolderEntry,
            "other.txt",
            &["v docs", "- a.txt", "- other.txt"],
        ),
    ] {
        ede.click_row("notes.txt", 1);
        desk.signal(Signal::SIGSTOP);
        ede.command(command);
        ede.name_it(name);
        ede.sees("Waiting for web1…");
        ede.click_text();
        ede.write("abc");
        text += "abc";
        ede.sees(&text);
        desk.signal(Signal::SIGCONT);
        ede.sees_tree(tree);
        ede.sees(&match command {
            Command::RenameFolderEntry => format!("Renamed notes.txt to {name} on web1"),
            _ => format!("Created {name} on web1"),
        });
        ede.write("def");
        text += "def";
        ede.sees(&text);
        ede.press(KeyCode::Delete);
        assert!(!ede.has_dialog());
        assert!(!ede.lines()[0].contains("a.txt"), "{}", ede.lines()[0]);
    }
    // The file can be opened as any other.
    ede.click_row("a.txt", 2);
    ede.sees("Opened a.txt from web1");
}

/// What is typed right after the name of a new file is not for the text that is
/// still on screen.
#[test]
fn letters_after_a_new_file_do_not_go_into_the_one_before() {
    let Some(desk) = Desk::new() else { return };
    fs::create_dir(desk.remote.path("site")).unwrap();
    desk.remote.write("site/notes.txt", b"");
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["- notes.txt"]);
    for name in ["a", "b", "c"] {
        ede.click_row("notes.txt", 2);
        ede.until("not shown", |_| ede.status().contains("Ln 1, Col 1 "));
        ede.has_loaded();
        ede.click_row("notes.txt", 1);
        ede.command(Command::NewFolderFile);
        ede.write(name);
        let (mut keys, tab) = (vec![KeyCode::Enter], format!("{name} ×"));
        while !ede.lines()[0].contains(&tab) {
            // Not one after the other is on screen, as `press` does.
            for code in keys.drain(..) {
                let key = Input::Key(KeyEvent::new(code, KeyModifiers::NONE));
                ede.keys.send(key).unwrap();
                ede.sent += 1;
            }
            keys.push(KeyCode::Char('x'));
            thread::sleep(Duration::from_millis(1));
        }
    }
    ede.click_row("notes.txt", 2);
    ede.until("changed", |_| {
        ede.lines()[2].contains("  1  ") && ede.status().contains("0 B")
    });
}

/// The answer to a rename comes late, and the row goes elsewhere in the tree. It
/// is still the selected one.
#[test]
fn a_late_rename_keeps_its_row_selected() {
    let Some(desk) = Desk::new() else { return };
    fs::create_dir(desk.remote.path("site")).unwrap();
    for name in ["a.txt", "b.txt", "notes.txt"] {
        desk.remote.write(format!("site/{name}"), b"");
    }
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["- a.txt", "- b.txt", "- notes.txt"]);
    ede.click_row("notes.txt", 2);
    ede.sees("Opened notes.txt from web1");
    ede.has_loaded();
    ede.click_row("a.txt", 1);
    desk.signal(Signal::SIGSTOP);
    ede.command(Command::RenameFolderEntry);
    ede.name_it("z.txt");
    ede.sees("Waiting for web1…");
    ede.click_text();
    ede.write("a");
    // Nothing else is changed before that has an answer.
    ede.command(Command::NewFolderFile);
    ede.sees("Waiting for web1…");
    desk.signal(Signal::SIGCONT);
    ede.sees_tree(&["- b.txt", "- notes.txt", "- z.txt"]);
    assert!(!ede.screen().contains("Waiting for web1…"));
    ede.command(Command::FocusFolderPanel);
    ede.command(Command::DeleteFolderEntry);
    ede.sees("[Delete]");
    assert_eq!(ede.head().1, "Delete the file z.txt?");
}

/// A folder is being renamed, and the user has gone to an entry in it.
#[test]
fn an_entry_in_a_renamed_folder_stays_selected() {
    let Some(desk) = Desk::new() else { return };
    for name in ["docs", "logs"] {
        fs::create_dir_all(desk.remote.path("site").join(name)).unwrap();
    }
    for name in ["logs/one", "logs/two", "notes.txt"] {
        desk.remote.write(format!("site/{name}"), b"");
    }
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["> docs", "> logs", "- notes.txt"]);
    ede.click_row("logs", 2);
    ede.sees_tree(&["> docs", "v logs", "  - one", "  - two", "- notes.txt"]);
    ede.click_row("logs", 1);
    desk.signal(Signal::SIGSTOP);
    ede.command(Command::RenameFolderEntry);
    ede.name_it("archive");
    ede.sees("Waiting for web1…");
    ede.click_row("two", 1);
    desk.signal(Signal::SIGCONT);
    ede.sees_tree(&["v archive", "  - one", "  - two", "> docs", "- notes.txt"]);
    ede.command(Command::DeleteFolderEntry);
    ede.sees("[Delete]");
    assert_eq!(ede.head().1, "Delete the file two?");
}

/// The answer to a rename is lost, and the folder is listed before ede can ask
/// what became of it: another ede has the lock for that.
#[test]
fn a_lost_rename_keeps_its_row_selected() {
    let Some(desk) = Desk::new() else { return };
    let site = desk.remote.path("site");
    fs::create_dir(&site).unwrap();
    for name in ["a.txt", "b.txt", "c.txt"] {
        desk.remote.write(format!("site/{name}"), b"");
    }
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["- a.txt", "- b.txt", "- c.txt"]);
    // Done by the server, and then not.
    for (old, new, is_done, tree) in [
        ("a.txt", "z.txt", true, ["- b.txt", "- c.txt", "- z.txt"]),
        ("b.txt", "y.txt", false, ["- c.txt", "- x.txt", "- z.txt"]),
    ] {
        let files = ede.hold().files().unwrap();
        let (cut, from) = (files.clone(), site.join(old));
        let to = site.join(if is_done { new } else { "x.txt" });
        files.at_each_step(move |step| {
            if step == Step::Change {
                fs::rename(&from, &to).unwrap();
                cut.cut();
            }
            Ok(())
        });
        ede.connections.pass(Duration::ZERO);
        ede.click_row(old, 1);
        ede.command(Command::RenameFolderEntry);
        ede.name_it(new);
        ede.sees(&format!("ede checks later whether {old} was"));
        let profile = desk.root.path().join("state");
        let lock = ServerSaves::try_hold(Some(&profile)).unwrap().unwrap();
        ede.sees_after_tries(if is_done { "- z.txt" } else { "- x.txt" });
        ede.sees_tree(&tree);
        drop(lock);
        let (told, asked) = match is_done {
            true => ("Renamed a.txt to z.txt on web1", "z.txt"),
            false => ("neither b.txt nor y.txt exists.", "c.txt"),
        };
        ede.sees(told);
        ede.command(Command::DeleteFolderEntry);
        ede.sees("[Delete]");
        assert_eq!(ede.head().1, format!("Delete the file {asked}?"));
        ede.press(KeyCode::Esc);
        ede.has_closed();
        ede.until("not back", |_| ede.away().is_none());
    }
}

/// As long as the server does not answer, the panel takes no other change and
/// says why. All else in it works.
#[test]
fn the_panel_can_be_used_while_it_waits() {
    let Some(desk) = Desk::new() else { return };
    fs::create_dir_all(desk.remote.path("site/logs")).unwrap();
    for name in ["a.txt", "notes.txt"] {
        desk.remote.write(format!("site/{name}"), b"");
    }
    let mut ede = desk.start();
    ede.open_site(&desk);
    let tree = ["> logs", "- a.txt", "- notes.txt"];
    ede.sees_tree(&tree);
    let waits = "Waiting for web1…";
    let goes_on = |ede: &mut Program| {
        ede.command(Command::FocusFolderPanel);
        ede.until("the text stayed", |screen| !screen.contains(waits));
    };
    ede.click_row("a.txt", 1);
    desk.signal(Signal::SIGSTOP);
    ede.command(Command::NewFolderDirectory);
    ede.name_it("new");
    ede.sees(waits);
    // Nothing can be changed about the name, and what is asked for is asked for.
    ede.press(KeyCode::Char('x'));
    assert!(ede.screen().contains(waits), "{}", ede.screen());
    ede.press(KeyCode::Esc);
    assert!(ede.screen().contains(waits), "{}", ede.screen());
    ede.sees_tree(&tree);
    for button in ["[+File]", "[+Dir]", "[Ren]"] {
        goes_on(&mut ede);
        ede.click(button);
        ede.sees(waits);
        ede.sees_tree(&tree);
    }
    // The menu for the new folder comes when that is there, until the next key.
    ede.command(Command::FolderContextMenu);
    ede.sees(waits);
    goes_on(&mut ede);
    let place = ede.place("a.txt");
    ede.mouse(MouseEventKind::Down(MouseButton::Right), place);
    ede.sees(waits);
    assert!(!ede.has_dialog());
    ede.click_row("notes.txt", 2);
    ede.until("no tab", |_| ede.lines()[0].contains("notes.txt ×"));
    desk.signal(Signal::SIGCONT);
    ede.sees_tree(&["> logs", "v new", "- a.txt", "- notes.txt"]);
    ede.has_loaded();
    assert!(!ede.screen().contains(waits), "{}", ede.screen());
}

/// The keys of a name that is on its way. Up and Down go to another row, the
/// others say what ede waits for.
#[test]
fn keys_in_a_name_that_waits() {
    let Some(desk) = Desk::new() else { return };
    fs::create_dir(desk.remote.path("site")).unwrap();
    for name in ["a.txt", "b.txt", "c.txt"] {
        desk.remote.write(format!("site/{name}"), b"");
    }
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["- a.txt", "- b.txt", "- c.txt"]);
    ede.click_row("a.txt", 1);
    desk.signal(Signal::SIGSTOP);
    ede.command(Command::RenameFolderEntry);
    ede.name_it("z.txt");
    ede.sees("Waiting for web1…");
    for code in [KeyCode::Enter, KeyCode::Backspace, KeyCode::Char('x')] {
        ede.press(code);
        assert!(
            ede.status().contains("Waiting for web1…"),
            "{}",
            ede.screen()
        );
        ede.sees_tree(&["- z.txt", "- b.txt", "- c.txt"]);
    }
    ede.press(KeyCode::Down);
    ede.sees_tree(&["- a.txt", "- b.txt", "- c.txt"]);
    desk.signal(Signal::SIGCONT);
    ede.sees_tree(&["- b.txt", "- c.txt", "- z.txt"]);
    ede.sees("Renamed a.txt to z.txt on web1");
    ede.command(Command::DeleteFolderEntry);
    ede.sees("[Delete]");
    assert_eq!(ede.head().1, "Delete the file b.txt?");
}

/// The first press of a double-click closes the field of a new name, and the
/// rows below that move up. The second one is for the same entry.
#[test]
fn a_double_click_below_a_new_name_opens_what_is_there() {
    let Some(desk) = Desk::new() else { return };
    fs::create_dir(desk.remote.path("site")).unwrap();
    for name in ["a.txt", "b.txt", "c.txt"] {
        desk.remote.write(format!("site/{name}"), b"");
    }
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["- a.txt", "- b.txt", "- c.txt"]);
    for (at, name) in ["b.txt", "c.txt"].into_iter().enumerate() {
        ede.click_row("a.txt", 1);
        desk.signal(Signal::SIGSTOP);
        ede.command(Command::NewFolderDirectory);
        ede.name_it(&format!("new{at}"));
        ede.sees("Waiting for web1…");
        ede.click_row(name, 2);
        desk.signal(Signal::SIGCONT);
        ede.until("no tab", |_| ede.lines()[0].contains(&format!("{name} ×")));
        ede.sees(&format!("v new{at}"));
        ede.has_loaded();
    }
}

/// The name field is gone before the user has left it: the folder was listed
/// with the new name before the answer, or a dialog came over it. What is typed
/// next does not go into the document.
#[test]
fn letters_for_a_name_that_is_gone_change_no_text() {
    let Some(desk) = Desk::new() else { return };
    let site = desk.remote.path("site");
    fs::create_dir(&site).unwrap();
    for name in ["a.txt", "notes.txt"] {
        desk.remote.write(format!("site/{name}"), b"");
    }
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["- a.txt", "- notes.txt"]);
    ede.click_row("notes.txt", 2);
    ede.sees("Opened notes.txt from web1");
    ede.has_loaded();
    // The next Enter is the user's own again.
    let is_unchanged = |ede: &mut Program, end: &[KeyCode]| {
        ede.write("xyz");
        end.iter().for_each(|code| ede.press(*code));
        ede.press(KeyCode::Backspace);
        let lines = ede.lines();
        assert!(!lines[0].contains('*'), "{}", ede.screen());
        assert!(!lines[0].contains("a.txt"), "{}", ede.screen());
        assert!(!ede.screen().contains("xy"), "{}", ede.screen());
    };
    let rest = [KeyCode::Char(' '), KeyCode::Char(' '), KeyCode::Enter];

    for is_sent in [false, true] {
        for command in [Command::Help, Command::Sessions, Command::FolderOptions] {
            ede.click_row("a.txt", 1);
            ede.command(Command::NewFolderFile);
            if is_sent {
                desk.signal(Signal::SIGSTOP);
                ede.name_it("a.txt");
                ede.sees("Waiting for web1…");
            }
            ede.command(command);
            ede.press(KeyCode::Esc);
            ede.has_closed();
            is_unchanged(&mut ede, &rest);
            if is_sent {
                desk.signal(Signal::SIGCONT);
                ede.sees("a.txt already exists");
            }
            ede.sees_tree(&["- a.txt", "- notes.txt"]);
        }
    }

    let (go, going) = mpsc::channel::<()>();
    let going = Mutex::new(going);
    let (from, to) = (site.join("a.txt"), site.join("z.txt"));
    ede.hold().files().unwrap().at_each_step(move |step| {
        if step == Step::Change {
            // As if the server had done it already.
            fs::rename(&from, &to).unwrap();
            let _ = going.lock().unwrap().recv();
            fs::rename(&to, &from).unwrap();
        }
        Ok(())
    });
    ede.click_row("a.txt", 1);
    ede.command(Command::RenameFolderEntry);
    ede.name_it("z.txt");
    ede.sees_tree(&["- notes.txt", "- z.txt"]);
    is_unchanged(&mut ede, &rest);
    go.send(()).unwrap();
    ede.sees("Renamed a.txt to z.txt on web1");
    is_unchanged(&mut ede, &[]);
    ede.command(Command::DeleteFolderEntry);
    ede.sees("[Delete]");
    assert_eq!(ede.head().1, "Delete the file z.txt?");
    ede.press(KeyCode::Esc);
    ede.has_closed();
    ede.press(KeyCode::Enter);
    ede.sees("Opened z.txt from web1");
}

/// The server renames an entry, and the connection ends with its answer. What
/// became of it is told after the reconnect, longer than the news of that.
#[test]
fn a_rename_without_an_answer_is_told_later() {
    let Some(desk) = Desk::new() else { return };
    let site = desk.remote.path("site");
    fs::create_dir(&site).unwrap();
    desk.remote.write("site/notes.txt", b"");
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["- notes.txt"]);
    let files = ede.hold().files().unwrap();
    let cut = files.clone();
    files.at_each_step(move |step| {
        if step == Step::Change {
            fs::rename(site.join("notes.txt"), site.join("other.txt")).unwrap();
            cut.cut();
        }
        Ok(())
    });
    ede.connections.pass(Duration::ZERO);
    ede.click_row("notes.txt", 1);
    ede.command(Command::RenameFolderEntry);
    ede.name_it("other.txt");
    ede.sees("ede checks later whether notes.txt was");
    ede.sees_after_tries("Renamed notes.txt to other.txt on web1");
    ede.sees_tree(&["- other.txt"]);
    thread::sleep(Duration::from_millis(300));
    assert!(
        ede.screen()
            .contains("Renamed notes.txt to other.txt on web1")
    );
}

/// The user leaves the session before the server answers, and is back by then.
/// The panel is a new one, so the status line tells what became of it.
#[test]
fn an_answer_is_told_after_the_user_was_elsewhere() {
    let Some(desk) = Desk::new() else { return };
    let site = desk.remote.path("site");
    fs::create_dir(&site).unwrap();
    desk.remote.write("site/notes.txt", b"");
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["- notes.txt"]);
    let there = "site @ web1";
    for (command, name, told) in [
        (Command::NewFolderFile, "dup", "dup already exists."),
        (Command::NewFolderFile, "new", "Created new on web1"),
        (
            Command::RenameFolderEntry,
            "other.txt",
            "Renamed notes.txt to other.txt on web1",
        ),
    ] {
        ede.click_row("notes.txt", 1);
        desk.signal(Signal::SIGSTOP);
        ede.command(command);
        ede.name_it(name);
        ede.sees("Waiting for web1…");
        if name == "dup" {
            fs::write(site.join(name), "").unwrap();
        }
        for (key, is_there) in [(KeyCode::Up, false), (KeyCode::Down, true)] {
            ede.command(Command::Sessions);
            ede.sees("default");
            ede.sees(there);
            ede.press(key);
            ede.press(KeyCode::Enter);
            ede.has_closed();
            ede.until("not gone", |_| ede.lines()[0].contains(there) == is_there);
        }
        desk.signal(Signal::SIGCONT);
        ede.sees(told);
        ede.sees("notes.txt");
        ede.command(Command::RefreshFolderPanel);
        ede.sees(name);
    }

    // The connection ends while the user is elsewhere.
    let files = ede.hold().files().unwrap();
    let cut = files.clone();
    let (go, going) = mpsc::channel::<()>();
    let going = Mutex::new(going);
    files.at_each_step(move |step| {
        if step == Step::Change {
            let _ = going.lock().unwrap().recv();
            cut.cut();
        }
        Ok(())
    });
    ede.click_row("other.txt", 1);
    ede.command(Command::RenameFolderEntry);
    ede.name_it("third.txt");
    ede.command(Command::Sessions);
    ede.sees("default");
    ede.sees(there);
    ede.press(KeyCode::Up);
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.until("not gone", |_| !ede.lines()[0].contains(there));
    ede.connections.pass(Duration::ZERO);
    go.send(()).unwrap();
    ede.sees("Connection to web1 lost. ede checks later whether other.txt was");
    ede.sees_after_tries("other.txt was not renamed");
}

/// The server does not answer to a confirmed Delete: the user can leave the
/// dialog, and nothing is deleted.
#[test]
fn a_delete_that_waits_can_be_cancelled() {
    let Some(desk) = Desk::new() else { return };
    fs::create_dir(desk.remote.path("site")).unwrap();
    let notes = desk.remote.write("site/notes.txt", b"");
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["- notes.txt"]);
    for at in 0..3 {
        ede.click_row("notes.txt", 1);
        ede.command(Command::DeleteFolderEntry);
        ede.sees("[Delete]");
        desk.signal(Signal::SIGSTOP);
        ede.click("[Delete]");
        ede.sees("Waiting for web1…");
        assert_eq!(ede.head().1, "Delete the file notes.txt?");
        assert!(!ede.screen().contains("[Delete]"), "{}", ede.screen());
        match at {
            0 => ede.press(KeyCode::Esc),
            1 => ede.press(KeyCode::Enter),
            _ => ede.click_beside(),
        }
        ede.has_closed();
        desk.signal(Signal::SIGCONT);
        ede.command(Command::RefreshFolderPanel);
        thread::sleep(Duration::from_millis(300));
        assert!(notes.exists());
        ede.sees_tree(&["- notes.txt"]);
    }
    // And it can be deleted afterwards.
    ede.click_row("notes.txt", 1);
    ede.command(Command::DeleteFolderEntry);
    ede.sees("[Delete]");
    ede.click("[Delete]");
    ede.sees("Deleted notes.txt on web1.");
    assert!(!notes.exists());
}

/// A saved folder comes on screen while its server is disconnected by the user:
/// nothing is on its way, so the panel says so and has the way to change that.
#[test]
fn a_folder_of_a_disconnected_server_offers_a_retry() {
    let Some(desk) = Desk::new() else { return };
    fs::create_dir_all(desk.remote.path("site/logs")).unwrap();
    desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["> logs"]);
    ede.keys.send(Input::Command(Command::Quit)).unwrap();
    ede.has_ended();

    let mut ede = desk.start();
    ede.sees("New Scratch");
    open(&mut ede, &desk, "notes.txt");
    ede.command(Command::DisconnectServer);
    ede.sees("(disconnected)");
    ede.command(Command::Sessions);
    ede.sees("site @ web1");
    ede.click("site @ web1");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees_tree(&["Not connected to web1", "[Retry]"]);
    ede.click("[Retry]");
    ede.sees_tree(&["> logs"]);
    // The tree stays where the user has it, and a folder in it says the same.
    ede.command(Command::DisconnectServer);
    ede.sees("(disconnected)");
    ede.click_row("logs", 2);
    ede.sees_tree(&["v logs", "  Not connected to web1"]);
}

/// The part of the tree that the user looks at stays when the connection drops
/// and comes back. The selected entry can be elsewhere.
#[test]
fn the_tree_does_not_jump_when_the_connection_drops() {
    let Some(desk) = Desk::new() else { return };
    fs::create_dir(desk.remote.path("site")).unwrap();
    for at in 0..60 {
        desk.remote.write(format!("site/z{at:02}"), b"");
    }
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees("- z05");
    ede.click_row("z01", 1);
    for _ in 0..5 {
        ede.mouse(MouseEventKind::ScrollDown, (5, 9));
    }
    ede.until("not scrolled", |_| !ede.panel()[2].contains("z0"));
    let shown = ede.panel()[2..].to_vec();
    ede.lose(&desk);
    ede.sees("(reconnecting)");
    assert_eq!(ede.panel()[2..], shown);
    desk.remote.server.come_back();
    ede.sees_after_tries("site @ web1  ");
    assert_eq!(ede.panel()[2..], shown);
}

/// The user has gone to another session when the connection ends a deletion:
/// how far it came stays in sight there, before the news of the connection.
#[test]
fn a_cut_deletion_is_told_in_another_session() {
    let Some(desk) = Desk::new() else { return };
    let site = desk.remote.path("site");
    fs::create_dir_all(site.join("logs")).unwrap();
    for at in 0..300 {
        desk.remote.write(format!("site/logs/{at}"), b"");
    }
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["> logs"]);
    ede.click_row("logs", 1);
    ede.command(Command::DeleteFolderEntry);
    ede.sees("Delete the folder logs with 300 files and 0 folders?");
    let files = ede.hold().files().unwrap();
    let (cut, rounds) = (files.clone(), Mutex::new(0));
    let (go, going) = mpsc::channel::<()>();
    let going = Mutex::new(going);
    files.at_each_step(move |step| {
        if step == Step::Check {
            let mut rounds = rounds.lock().unwrap();
            *rounds += 1;
            if *rounds == 3 {
                let _ = going.lock().unwrap().recv();
                cut.cut();
            }
        }
        Ok(())
    });
    ede.click("[Delete]");
    ede.sees("Deleting logs");
    ede.command(Command::Sessions);
    ede.sees("  default");
    ede.press(KeyCode::Up);
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.until("not gone on", |_| !ede.lines()[0].contains("site @ web1"));
    // Time stands still, so that nobody tries to connect yet.
    ede.connections.pass(Duration::ZERO);
    go.send(()).unwrap();
    let told = "Delete of logs was cut off after 64 entries. The rest is still on web1.";
    ede.sees(told);
    ede.until("not back", |_| {
        ede.tries_now();
        ede.hold().files().is_some_and(|now| !now.is_same(&files))
    });
    thread::sleep(Duration::from_millis(300));
    assert!(ede.screen().contains(told), "{}", ede.screen());
    ede.press(KeyCode::Down);
    ede.sees("Reconnected to web1");
}

/// Find in the session of a server's folder looks at the open tabs, and says
/// that the other files were not searched. This computer's folder of the same
/// path is not searched either.
#[test]
fn find_says_that_a_folder_of_a_server_is_not_searched() {
    let Some(desk) = Desk::new() else { return };
    fs::create_dir(desk.remote.path("site")).unwrap();
    for name in ["a.txt", "b.txt"] {
        desk.remote.write(format!("site/{name}"), b"needle\n");
    }
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["- a.txt", "- b.txt"]);
    ede.click_row("a.txt", 2);
    ede.sees("1 needle");
    ede.command(Command::Find);
    ede.write("needle");
    ede.click("Options");
    thread::sleep(crate::input::CLICK_INTERVAL);
    ede.click("[Current tab]");
    ede.sees(">Current session<");
    ede.click("[Find]");
    // The list has the focus now. That would end a click that has begun.
    ede.sees("1 of 1 match");
    ede.click("[Summary]");
    ede.sees("a.txt · 1 match · Complete");
    ede.press(KeyCode::End);
    ede.sees("Files that are not open were not searched on web1");
    assert!(!ede.dialog().iter().any(|line| line.contains("b.txt")));
}

/// Save As in the session of a server's folder starts in that folder, also for a
/// page that has no file yet.
#[test]
fn save_as_starts_in_the_opened_folder() {
    let Some(desk) = Desk::new() else { return };
    fs::create_dir_all(desk.remote.path("site/logs")).unwrap();
    desk.remote.write("site/logs/a.txt", b"one\n");
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["> logs"]);
    ede.click_row("logs", 2);
    ede.sees_tree(&["v logs", "  - a.txt"]);
    ede.click_row("a.txt", 2);
    ede.sees("1 one");
    ede.sees("Opened a.txt from web1");
    for _ in 0..2 {
        ede.command(Command::SaveAs);
        ede.sees("Server");
        ede.until("no list", |_| ede.files() == ["> logs/"]);
        assert_eq!(ede.row("Path"), "HOME/site/");
        ede.press(KeyCode::Esc);
        ede.has_closed();
        ede.command(Command::New);
        ede.sees("Untitled");
        ede.sees("Ln 1, Col 1 ");
    }
}

/// Another way to this port, on which everything takes `delay` longer in each
/// direction. Returns its port.
fn slow_way(to: u16, delay: Duration) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        while let Ok((near, _)) = listener.accept() {
            let far = TcpStream::connect(("127.0.0.1", to)).unwrap();
            let back = (far.try_clone().unwrap(), near.try_clone().unwrap());
            for (from, to) in [(near, far), back] {
                from.set_nodelay(true).unwrap();
                thread::spawn(move || relay(from, to, delay));
            }
        }
    });
    port
}

fn relay(mut from: TcpStream, mut to: TcpStream, delay: Duration) {
    let (sender, received) = mpsc::channel::<(Instant, Vec<u8>)>();
    thread::spawn(move || {
        for (at, bytes) in received {
            thread::sleep(at.saturating_duration_since(Instant::now()));
            if to.write_all(&bytes).is_err() {
                break;
            }
        }
        let _ = to.shutdown(Shutdown::Both);
    });
    let mut buffer = vec![0; 64 << 10];
    while let Ok(read @ 1..) = from.read(&mut buffer) {
        let bytes = buffer[..read].to_vec();
        if sender.send((Instant::now() + delay, bytes)).is_err() {
            break;
        }
    }
}

/// C14: a server that is far away. A folder of 5,000 entries is listed in under
/// 5 seconds, and no key waits for it.
#[test]
fn a_large_folder_over_a_slow_connection() {
    let Some(desk) = Desk::new() else { return };
    let big = desk.remote.path("site/big");
    fs::create_dir_all(&big).unwrap();
    for at in 0..5_000 {
        fs::write(
            big.join(format!("{at:04} with a name of a usual length")),
            "",
        )
        .unwrap();
    }
    desk.remote.write("site/notes.txt", b"");
    let server = &desk.remote.server;
    let port = slow_way(server.port(), Duration::from_millis(100));
    let config = desk.root.path().join("config/config.toml");
    let text = fs::read_to_string(&config).unwrap();
    let text = text.replace(
        &format!("port = {}", server.port()),
        &format!("port = {port}"),
    );
    fs::write(&config, text).unwrap();
    let known = desk.remote.fixture.home.join("known");
    server.make_known(&known, &format!("[127.0.0.1]:{port}"));

    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["> big", "- notes.txt"]);
    ede.click_row("notes.txt", 2);
    ede.sees("Opened notes.txt from web1");
    let key = |ede: &mut Program| {
        let began = Instant::now();
        ede.press(KeyCode::Char('x'));
        let took = began.elapsed();
        thread::sleep(Duration::from_millis(20));
        took
    };
    // How long nine of ten keys take at most. Other tests use the processor
    // too, so that this is not always short.
    let most = |waits: &mut Vec<Duration>| {
        waits.sort_unstable();
        waits[waits.len() * 9 / 10]
    };
    let mut before: Vec<_> = (0..20).map(|_| key(&mut ede)).collect();
    let began = Instant::now();
    ede.click_row("big", 2);
    ede.mouse(MouseEventKind::Down(MouseButton::Left), (50, 9));
    ede.mouse(MouseEventKind::Up(MouseButton::Left), (50, 9));
    let mut waits = Vec::new();
    while !ede.panel().iter().any(|row| row.contains("- 0000")) {
        assert!(began.elapsed() < 30 * SECOND, "{}", ede.screen());
        waits.push(key(&mut ede));
    }
    let took = began.elapsed();
    let (before, most) = (most(&mut before), most(&mut waits));
    // On a computer that has nothing else to do.
    if before < Duration::from_millis(20) {
        assert!(took < 5 * SECOND, "{took:?}");
    }
    let limit = Duration::from_millis(100).max(4 * before);
    assert!(most < limit, "{most:?}, and {before:?} before");
    ede.sees(&"x".repeat(20 + waits.len().min(40)));
}
