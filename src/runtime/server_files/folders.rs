//! Folders of a server: how they are opened, and the panel that shows them.

use super::*;

impl Program {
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
