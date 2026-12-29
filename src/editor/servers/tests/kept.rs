//! Edits that are kept when ede is quit, and what becomes of them.

use super::*;
use crate::document::Found;

/// How a file of a server is changed by somebody else.
type Change = fn(&Path);

impl Setup {
    /// The texts in the recovery store, sorted.
    fn stored(&self) -> Vec<String> {
        let folder = self.options().root.join("objects");
        let mut texts = Vec::new();
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let text = fs::read(&path).unwrap();
            texts.push(String::from_utf8_lossy(&text).into_owned());
        }
        texts.sort();
        texts
    }

    /// The next window, which shows the session of the server and waits.
    #[track_caller]
    fn next_window(&self) -> Window {
        let mut window = self.window();
        if window.local.session_server().is_none() {
            window.act(Action::SelectSession(window.other_session()));
        }
        assert!(window.local.unconnected().is_some());
        window
    }
}

impl Window {
    /// Answer the question at Quit with Keep Edits.
    fn keep(&mut self) -> Result<(), String> {
        let tab = self.local.tab.screen.tab.unwrap();
        self.keep_of(tab)
    }

    fn keep_of(&mut self, tab: TabId) -> Result<(), String> {
        let after = After::QuitTab(tab);
        self.act(Action::Guard(after));
        self.act(Action::KeepEdits(after));
        let mut result = None;
        self.until("no answer", |window| {
            result = result.take().or(window.inbox.try_iter().fold(None, |found, event| {
                match event {
                    Event::Proceed(_, about) if about == after => Some(Ok(())),
                    Event::NotKept(_, about, reason) if about == after => Some(Err(reason)),
                    _ => found,
                }
            }));
            result.is_some()
        });
        result.unwrap()
    }

    /// Whether the row of the tab on screen has kept edits.
    fn has_kept(&self) -> bool {
        let tab = self.local.tab.screen.tab.unwrap();
        let row = self.local.tabs.with_id(tab).unwrap().shared.as_ref().unwrap();
        row.row().kind.kept().is_some()
    }

    fn undo(&mut self) {
        self.local.action(Action::Command(Command::Undo)).unwrap();
    }

    fn is_modified(&self) -> bool {
        self.local.tab.screen.modified
    }

    /// Save, and return what came of it.
    #[track_caller]
    fn save_result(&mut self) -> SaveResult {
        self.result_of(Action::Save(None))
    }

    #[track_caller]
    fn result_of(&mut self, action: Action) -> SaveResult {
        self.results();
        self.act(action);
        self.saved();
        let mut results = self.results();
        assert_eq!(results.len(), 1, "{results:?}");
        results.pop().unwrap().1
    }
}

/// Edit `notes.txt` while its server is away, keep that and quit. The other
/// party then does this to the file.
fn kept(setup: &Setup, change: Change) -> PathBuf {
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.lose(setup);
    window.insert("mine ");
    assert_eq!(window.keep(), Ok(()));
    window.close();
    setup.remote.server.come_back();
    change(&notes);
    notes
}

/// C6: the edits of two tabs are kept, come back on top of what the server has,
/// and are gone from the profile once they are saved.
#[test]
fn edits_are_kept_and_come_back() {
    let Some(setup) = Setup::new() else { return };
    let one = setup.remote.write("one.txt", b"one\r\n");
    let two = setup.remote.write("two.txt", "\u{feff}two\n".as_bytes());
    let mut window = setup.window();
    window.open(&[&one, &two]);
    window.lose(&setup);
    window.insert("2 ");
    let ids = [window.tab("one.txt"), window.tab("two.txt")];
    window.act(Action::Switch(ids[0]));
    window.insert("1 ");
    for id in ids {
        assert_eq!(window.keep_of(id), Ok(()));
    }
    let stored = ["1 one\r\n", "one\r\n", "\u{feff}2 two\n", "\u{feff}two\n"];
    let mut stored = stored.map(String::from);
    stored.sort();
    assert_eq!(setup.stored(), stored);
    window.close();
    setup.remote.server.come_back();
    assert_eq!(fs::read(&one).unwrap(), b"one\r\n");

    let mut window = setup.next_window();
    window.local.summarize();
    let tabs = window.local.tab.screen.tabs.clone();
    assert!(tabs.iter().all(|tab| tab.modified), "{tabs:?}");
    let page = window.local.unconnected().unwrap();
    assert!(page.has_kept);
    window.connect();
    for (name, base, path) in [
        ("one.txt", "one\r\n", &one),
        ("two.txt", "two\n", &two),
    ] {
        window.act(Action::Switch(window.tab(name)));
        window.settled();
        let edit = if name == "one.txt" { "1 " } else { "2 " };
        assert_eq!(window.text(), format!("{edit}{base}"));
        assert_eq!(window.message(), format!("Restored your kept edits to {name}"));
        assert!(window.is_modified() && window.has_kept());
        window.undo();
        assert_eq!(window.text(), base);
        assert!(!window.is_modified());
        window.local.action(Action::Command(Command::Redo)).unwrap();
        assert_eq!(window.save_result(), SaveResult::Saved);
        assert_eq!(window.message(), format!("Saved {name} to web1"));
        assert!(!window.has_kept() && !window.is_modified());
        let text = fs::read_to_string(path).unwrap();
        assert_eq!(text.trim_start_matches('\u{feff}'), window.text());
        assert_eq!(text.starts_with('\u{feff}'), name == "two.txt");
    }
    assert_eq!(setup.stored(), [""; 0]);
    window.close();
    let mut window = setup.next_window();
    window.connect();
    assert!(!window.is_modified());
    window.close();
}

/// C7: what the tab says, and what a save does then, for everything that can
/// have become of the file.
#[test]
fn the_file_can_have_changed_meanwhile() {
    let changed = "The file changed on web1 meanwhile, Save asks before it replaces it.";
    let gone = "The file is gone from web1, Save As writes it again.";
    let unclear = |reason: &str| {
        format!("The file on web1 could not be compared ({reason}), so Save will not replace it.")
    };
    let cases: [(&str, Change, String); 6] = [
        ("touch", |path| {
            let later = std::time::SystemTime::now() + Duration::from_secs(90);
            fs::File::options().write(true).open(path).unwrap().set_modified(later).unwrap();
        }, String::new()),
        ("changed", |path| fs::write(path, "theirs\n").unwrap(), changed.into()),
        ("gone", |path| fs::remove_file(path).unwrap(), gone.into()),
        ("folder", |path| {
            fs::remove_file(path).unwrap();
            fs::create_dir(path).unwrap();
        }, unclear("not a regular file")),
        ("link", |path| {
            fs::write(path.with_file_name("other"), "one\n").unwrap();
            fs::remove_file(path).unwrap();
            std::os::unix::fs::symlink("other", path).unwrap();
        }, unclear("its link leads elsewhere")),
        ("unreadable", |path| {
            fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
        }, unclear("Permission denied")),
    ];
    for (name, change, expected) in cases {
        if name == "unreadable" && nix::unistd::geteuid().is_root() {
            continue;
        }
        let Some(setup) = Setup::new() else { return };
        let notes = kept(&setup, change);
        let look = || (fs::symlink_metadata(&notes).ok().map(|it| (it.len(), it.file_type())), fs::read(&notes).ok());
        let before = look();
        let mut window = setup.next_window();
        window.connect();
        assert_eq!(window.text(), "mine one\n", "{name}");
        assert!(window.is_modified(), "{name}");
        let done = "Restored your kept edits to notes.txt";
        let message = if expected.is_empty() { done.into() } else { format!("{done}. {expected}") };
        assert_eq!(window.message(), message, "{name}");
        let result = window.save_result();
        if name == "touch" {
            assert_eq!(result, SaveResult::Saved);
            assert_eq!(fs::read(&notes).unwrap(), b"mine one\n");
            window.close();
            continue;
        }
        let SaveResult::ChangedMeanwhile(_, warning) = result else {
            panic!("{name}: {result:?}");
        };
        let is_file = matches!(warning.found, Found::File { len: 7, .. });
        assert_eq!(is_file, name == "changed", "{name}: {warning:?}");
        assert!(!warning.again, "{name}");
        assert_eq!(look(), before, "{name}");
        assert!(window.is_modified() && window.has_kept(), "{name}");
        assert_eq!(setup.stored(), ["mine one\n", "one\n"], "{name}");
        window.close();
    }
}

/// C7: somebody made the same change, so there is nothing to save.
#[test]
fn edits_that_are_there_already_end() {
    let Some(setup) = Setup::new() else { return };
    kept(&setup, |path| fs::write(path, "mine one\n").unwrap());
    let mut window = setup.next_window();
    window.connect();
    assert_eq!(window.text(), "mine one\n");
    assert!(!window.is_modified() && !window.has_kept());
    let expected = "notes.txt on web1 already has your kept edits";
    assert_eq!(window.message(), expected);
    assert_eq!(setup.stored(), [""; 0]);
    window.close();
}
