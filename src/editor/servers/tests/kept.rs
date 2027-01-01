//! Edits that are kept when ede is quit, and what becomes of them.

use super::*;
use crate::{document::Found, test_support::FailsAt};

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
    pub(super) fn next_window(&self) -> Window {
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

    pub(super) fn keep_of(&mut self, tab: TabId) -> Result<(), String> {
        let after = After::QuitTab(tab);
        // The answer to an earlier question can still be there.
        self.inbox.try_iter().count();
        self.act(Action::Guard(after));
        self.act(Action::KeepEdits(after));
        let mut result = None;
        self.until("no answer", |window| {
            result =
                result.take().or(window
                    .inbox
                    .try_iter()
                    .fold(None, |found, event| match event {
                        Event::Proceed(_, about) if about == after => Some(Ok(())),
                        Event::NotKept(_, about, reason) if about == after => Some(Err(reason)),
                        _ => found,
                    }));
            result.is_some()
        });
        result.unwrap()
    }

    /// Whether the row of the tab on screen has kept edits.
    fn has_kept(&self) -> bool {
        let tab = self.local.tab.screen.tab.unwrap();
        let row = self
            .local
            .tabs
            .with_id(tab)
            .unwrap()
            .shared
            .as_ref()
            .unwrap();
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
    for (name, base, path) in [("one.txt", "one\r\n", &one), ("two.txt", "two\n", &two)] {
        window.act(Action::Switch(window.tab(name)));
        window.settled();
        let edit = if name == "one.txt" { "1 " } else { "2 " };
        assert_eq!(window.text(), format!("{edit}{base}"));
        assert_eq!(
            window.message(),
            format!("Restored your kept edits to {name}")
        );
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
        (
            "touch",
            |path| {
                let later = std::time::SystemTime::now() + Duration::from_secs(90);
                fs::File::options()
                    .write(true)
                    .open(path)
                    .unwrap()
                    .set_modified(later)
                    .unwrap();
            },
            String::new(),
        ),
        (
            "changed",
            |path| fs::write(path, "theirs\n").unwrap(),
            changed.into(),
        ),
        ("gone", |path| fs::remove_file(path).unwrap(), gone.into()),
        (
            "folder",
            |path| {
                fs::remove_file(path).unwrap();
                fs::create_dir(path).unwrap();
            },
            unclear("not a regular file"),
        ),
        (
            "link",
            |path| {
                fs::write(path.with_file_name("other"), "one\n").unwrap();
                fs::remove_file(path).unwrap();
                std::os::unix::fs::symlink("other", path).unwrap();
            },
            unclear("its link leads elsewhere"),
        ),
        (
            "unreadable",
            |path| {
                fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
            },
            unclear("Permission denied"),
        ),
    ];
    for (name, change, expected) in cases {
        if name == "unreadable" && nix::unistd::geteuid().is_root() {
            continue;
        }
        let Some(setup) = Setup::new() else { return };
        let notes = kept(&setup, change);
        let look = || {
            (
                fs::symlink_metadata(&notes)
                    .ok()
                    .map(|it| (it.len(), it.file_type())),
                fs::read(&notes).ok(),
            )
        };
        let before = look();
        let mut window = setup.next_window();
        window.connect();
        assert_eq!(window.text(), "mine one\n", "{name}");
        assert!(window.is_modified(), "{name}");
        let done = "Restored your kept edits to notes.txt";
        let message = if expected.is_empty() {
            done.into()
        } else {
            format!("{done}. {expected}")
        };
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

/// C8: the save that was cut off before the quit had arrived, or had not. Both
/// is found out when the edits come back, with edits made after it or without, and also
/// when the user has given up that save in an earlier quit.
#[test]
fn a_save_that_was_cut_off_is_known_after_a_quit() {
    for (at, further, is_given_up) in [
        (Step::Confirm, false, false),
        (Step::Confirm, true, false),
        (Step::Confirm, true, true),
        (Step::Swap, false, false),
        (Step::Swap, true, false),
        (Step::Swap, true, true),
    ] {
        let Some(setup) = Setup::new() else { return };
        let notes = setup.remote.write("notes.txt", b"one\n");
        let mut window = setup.window();
        window.open(&[&notes]);
        window.insert("mine ");
        cut_off_at(&mut window, &setup, at, Action::Save(None));
        let arrived = at == Step::Confirm;
        let there = if arrived { "mine one\n" } else { "one\n" };
        assert_eq!(fs::read_to_string(&notes).unwrap(), there);
        if is_given_up {
            give_up(&mut window, "notes.txt", || {});
        }
        if further {
            window.insert("more ");
        }
        let text = window.text();
        assert_eq!(window.keep(), Ok(()));
        let mut stored = vec!["one\n".to_owned(), text.clone()];
        if further {
            stored.push("mine one\n".into());
        }
        stored.sort();
        assert_eq!(setup.stored(), stored, "{at:?} {further}");
        window.close();
        setup.remote.server.come_back();

        let mut window = setup.next_window();
        window.connect();
        assert_eq!(window.text(), text, "{at:?} {further}");
        if arrived && !further {
            assert!(!window.is_modified() && !window.has_kept());
        } else {
            let expected = "Restored your kept edits to notes.txt";
            assert_eq!(window.message(), expected, "{at:?} {further}");
            window.undo();
            assert_eq!(window.text(), there, "{at:?} {further}");
            assert!(!window.is_modified(), "{at:?} {further}");
            window.local.action(Action::Command(Command::Redo)).unwrap();
            assert_eq!(window.save_result(), SaveResult::Saved, "{at:?} {further}");
        }
        assert_eq!(fs::read_to_string(&notes).unwrap(), text);
        assert_eq!(setup.stored(), [""; 0]);
        assert_eq!(setup.remote.names(), ["notes.txt"]);
        window.close();
    }
}

/// C10 and C11: until they are saved, the edits come back as they were kept last.
#[test]
fn edits_stay_kept_until_they_are_saved() {
    let Some(setup) = Setup::new() else { return };
    let notes = kept(&setup, |_| ());
    // This one ends without a word.
    let mut window = setup.next_window();
    window.connect();
    window.insert("lost ");
    drop(window);
    let mut window = setup.next_window();
    window.connect();
    assert_eq!(window.text(), "mine one\n");
    window.insert("more ");
    window.lose(&setup);
    assert_eq!(window.keep(), Ok(()));
    let text = window.text();
    assert_eq!(setup.stored(), [text.clone(), "one\n".into()]);
    // The user stays after all, goes on, and keeps that instead.
    window.act(Action::CancelGuard);
    window.insert("again ");
    assert_eq!(window.keep(), Ok(()));
    let text = window.text();
    assert_eq!(setup.stored(), [text.clone(), "one\n".into()]);
    window.close();
    setup.remote.server.come_back();
    let mut window = setup.next_window();
    window.connect();
    assert_eq!(window.text(), text);
    // A save by the window that kept them ends them, too.
    window.lose(&setup);
    assert_eq!(window.keep(), Ok(()));
    window.act(Action::CancelGuard);
    window.come_back(&setup);
    assert_eq!(window.save_result(), SaveResult::Saved);
    assert_eq!(setup.stored(), [""; 0]);
    assert_eq!(fs::read_to_string(&notes).unwrap(), text);
    window.close();
}

impl Window {
    /// Ask to close this tab, and return what the window asks in turn.
    #[track_caller]
    fn asks_to_close(&mut self, tab: TabId) -> &'static str {
        self.inbox.try_iter().count();
        self.act(Action::Guard(After::Close(tab)));
        self.question()
    }

    #[track_caller]
    fn question(&mut self) -> &'static str {
        let mut asks = None;
        self.until("no question", |window| {
            asks = asks.or(window.inbox.try_iter().find_map(|event| match event {
                Event::Guard(_, _, true) => Some("unsaved"),
                Event::Guard(_, _, false) | Event::Proceed(..) => Some("nothing"),
                Event::KeptGuard(..) => Some("kept"),
                _ => None,
            }));
            asks.is_some()
        });
        asks.unwrap()
    }

    #[track_caller]
    fn remove(&mut self, tab: TabId) {
        self.act(Action::RemoveTab(tab));
        self.until("not closed", |window| {
            window.local.tabs.with_id(tab).is_none()
        });
    }
}

/// C9: what is discarded is gone from the profile, and nothing else is.
#[test]
fn kept_edits_can_be_discarded() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.lose(&setup);
    window.insert("mine ");
    let tab = window.tab("notes.txt");
    let quit = After::QuitTab(tab);
    // At the first question nothing is stored yet.
    for answer in [Action::CancelGuard, Action::Discard(quit, None)] {
        window.act(Action::Guard(quit));
        assert_eq!(window.question(), "unsaved");
        window.act(answer);
        assert_eq!(setup.stored(), [""; 0]);
    }
    assert_eq!(window.keep(), Ok(()));
    // Later the window that has them can discard them at Quit as well.
    window.act(Action::Guard(quit));
    assert_eq!(window.question(), "unsaved");
    window.act(Action::Discard(quit, None));
    assert_eq!(window.question(), "nothing");
    // The user can still cancel, so they go with the end of Quit.
    assert_eq!(setup.stored(), ["mine one\n", "one\n"]);
    assert!(window.has_kept());
    window.close();
    assert_eq!(setup.stored(), [""; 0]);
    setup.remote.server.come_back();
    let mut window = setup.next_window();
    assert!(!window.has_kept());
    window.connect();
    assert_eq!(window.text(), "one\n");
    window.lose(&setup);
    window.insert("mine ");
    assert_eq!(window.keep(), Ok(()));
    window.close();

    // Without its server the tab asks, and goes with its edits.
    let mut window = setup.next_window();
    let logins = setup.logins();
    let tab = window.tab("notes.txt");
    assert_eq!(window.asks_to_close(tab), "kept");
    window.act(Action::CancelGuard);
    assert_eq!(setup.stored(), ["mine one\n", "one\n"]);
    assert_eq!(window.asks_to_close(tab), "kept");
    window.act(Action::DiscardKept(After::Close(tab)));
    assert_eq!(window.question(), "nothing");
    window.remove(tab);
    assert_eq!(setup.stored(), [""; 0]);
    assert_eq!(setup.logins(), logins);
    window.close();
}

/// C9: a tab that has its edits back asks once, as any tab with unsaved changes.
/// When they were undone, it asks about the kept ones.
#[test]
fn a_tab_with_its_edits_back_asks_once() {
    for undone in [false, true] {
        let Some(setup) = Setup::new() else { return };
        let notes = kept(&setup, |_| ());
        let mut window = setup.next_window();
        window.connect();
        let tab = window.local.tab.screen.tab.unwrap();
        let close = After::Close(tab);
        if undone {
            window.undo();
            assert_eq!(window.asks_to_close(tab), "kept");
            window.act(Action::DiscardKept(close));
        } else {
            assert_eq!(window.asks_to_close(tab), "unsaved");
            window.act(Action::Discard(close, None));
        }
        assert_eq!(window.question(), "nothing");
        window.remove(tab);
        assert_eq!(setup.stored(), [""; 0]);
        assert_eq!(fs::read(&notes).unwrap(), b"one\n");
        window.close();
    }
}

/// C9: Close Session says how many tabs have kept edits, and discards them.
#[test]
fn a_session_goes_with_its_kept_edits() {
    let Some(setup) = Setup::new() else { return };
    kept(&setup, |_| ());
    for is_back in [false, true] {
        let mut window = setup.next_window();
        let session = window.session();
        if is_back {
            window.connect();
        }
        window.inbox.try_iter().count();
        let survey = CloseCommand::Survey(session);
        window.act(Action::CloseSession(survey));
        let counts = window.inbox.try_iter().find_map(|event| match event {
            Event::CloseSurvey(summary) => Some((summary.kept, summary.files)),
            _ => None,
        });
        // Its unsaved changes are what the user is asked about then.
        assert_eq!(counts, Some(if is_back { (0, 1) } else { (1, 0) }));
        if !is_back {
            window.close();
            continue;
        }
        window.undo();
        window.close_session(session);
        assert_eq!(setup.stored(), [""; 0]);
        window.close();
    }
}

/// C9: without the server, kept edits and an untitled tab can be copied to files
/// here. Nothing else changes.
#[test]
fn kept_text_can_be_copied_without_the_server() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup
        .remote
        .write("notes.txt", "\u{feff}one\r\n".as_bytes());
    let mut window = setup.window();
    window.open(&[&notes]);
    window.lose(&setup);
    window.insert("mine ");
    assert_eq!(window.keep(), Ok(()));
    window.act(Action::New);
    window.settled();
    window.insert("draft");
    window.until("not stored", |window| {
        window
            .local
            .tab
            .screen
            .message
            .contains("checkpoint retained")
    });
    window.close();
    let stored = setup.stored();

    let mut window = setup.next_window();
    let logins = setup.logins();
    let folder = setup.remote.path("copies");
    fs::create_dir(&folder).unwrap();
    let tabs = window.tabs();
    assert_eq!(tabs.len(), 2);
    for (name, text) in [("notes.txt", "\u{feff}mine one\r\n"), (&tabs[1], "draft")] {
        let tab = window.tab(name);
        let path = folder.join(name);
        window.told();
        window.act(Action::SaveCopy(tab, path.clone()));
        window.until("not copied", |window| window.local.export.is_none());
        let here = path.display();
        let expected = format!("Saved a copy of {name} to {here} on this computer");
        assert_eq!(window.told(), [expected]);
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }
    // From the question, into a file that is not there yet.
    let tab = window.tab("notes.txt");
    let copied = |window: &mut Window, name: &str| {
        let path = folder.join(name);
        window.act(Action::SaveKeptCopy(tab, path));
        let mut said = None;
        window.until("not copied", |window| {
            said = said
                .take()
                .or(window.inbox.try_iter().find_map(|event| match event {
                    Event::KeptCopied(about, text) if about == tab => Some(text),
                    _ => None,
                }));
            said.is_some()
        });
        said.unwrap()
    };
    assert_eq!(window.asks_to_close(tab), "kept");
    let refused = copied(&mut window, "notes.txt");
    assert!(refused.contains("already exists"), "{refused}");
    let done = copied(&mut window, "again.txt");
    assert!(done.starts_with("Saved a copy of notes.txt to "), "{done}");
    let copy = fs::read_to_string(folder.join("again.txt")).unwrap();
    assert_eq!(copy, "\u{feff}mine one\r\n");
    assert_eq!(setup.stored(), stored);
    assert_eq!(setup.logins(), logins);
    window.close();
}

impl Window {
    /// Begin to close this session: which plan, how many tabs have kept edits, and
    /// how many have unsaved changes.
    #[track_caller]
    fn survey(&mut self, session: Id) -> (u64, usize, usize) {
        self.inbox.try_iter().count();
        self.act(Action::CloseSession(CloseCommand::Survey(session)));
        let mut answer = None;
        self.until("no answer", |window| {
            let mut events = window.inbox.try_iter();
            answer = answer.or_else(|| {
                events.find_map(|event| match event {
                    Event::CloseSurvey(it) => Some((it.plan, it.kept, it.files)),
                    _ => None,
                })
            });
            answer.is_some()
        });
        answer.unwrap()
    }
}

/// Close Session can not save the scratches of a session one by one before somebody has
/// connected it. It says so, and does not wait for ever.
#[test]
fn scratches_of_a_session_that_is_not_connected_are_not_saved_one_by_one() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.act(Action::New);
    window.settled();
    window.insert("a scratch");
    let session = window.session();
    window.until("not stored", |window| {
        let tab = window.local.tab.screen.tab.unwrap();
        window.local.is_stored(tab)
    });
    window.close();

    let mut window = setup.next_window();
    let choice = |plan| CloseCommand::Choose(plan, CloseChoice::SaveIndividually);
    let ask = |window: &mut Window| {
        let (plan, ..) = window.survey(session);
        window.act(Action::CloseSession(choice(plan)));
        let mut answer = None;
        window.until("no answer", |window| {
            answer = answer
                .take()
                .or(window.inbox.try_iter().find_map(|event| match event {
                    Event::CloseSaveAs(..) => Some(true),
                    Event::Closed(_, Err(failure)) => {
                        assert_eq!(failure.message, "The Session is not connected.");
                        Some(false)
                    }
                    _ => None,
                }));
            answer.is_some()
        });
        answer.unwrap()
    };
    assert!(!ask(&mut window));
    window.connect();
    assert!(ask(&mut window));
    window.act(Action::CancelGuard);
    window.close();
}

/// C9: nobody closes a session with kept edits that they were not told of: such as
/// belong to another window, or were kept after the question.
#[test]
fn a_session_says_which_edits_go_with_it() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut one = setup.window();
    one.open(&[&notes]);
    let session = one.session();
    let mut two = setup.window();
    two.act(Action::SelectSession(session));
    two.connect();
    let (plan, kept, files) = two.survey(session);
    assert_eq!((kept, files), (0, 0));
    one.lose(&setup);
    one.insert("mine ");
    assert_eq!(one.keep(), Ok(()));
    one.close();
    two.until("not heard", |window| window.has_kept());
    let choose = CloseCommand::Choose(plan, CloseChoice::Close);
    two.act(Action::CloseSession(choose));
    let mut result = None;
    two.until("not refused", |window| {
        let mut events = window.inbox.try_iter();
        result = result.take().or_else(|| {
            events.find_map(|event| match event {
                Event::Closed(_, result) => Some(result),
                _ => None,
            })
        });
        result.is_some()
    });
    let refused = result.unwrap().unwrap_err().message;
    assert!(refused.contains("Review Close again"), "{refused}");
    assert_eq!(setup.stored(), ["mine one\n", "one\n"]);

    // The unsaved changes here are other ones.
    two.insert("other ");
    let (_, kept, files) = two.survey(session);
    assert_eq!((kept, files), (1, 1));
    two.close();
}

/// The same for edits that were kept so shortly before the question that this
/// window has not heard of them.
#[test]
fn a_session_says_which_edits_were_just_kept() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut one = setup.window();
    one.open(&[&notes]);
    let session = one.session();
    let mut two = setup.window();
    two.act(Action::SelectSession(session));
    two.connect();
    two.insert("other ");
    one.lose(&setup);
    one.insert("mine ");
    assert_eq!(one.keep(), Ok(()));
    one.close();
    assert!(!two.has_kept());
    let (_, kept, files) = two.survey(session);
    assert_eq!((kept, files), (1, 1));
    two.close();
}

/// Kept edits stay until their text is saved. A save of an older text that waited
/// is not made after them, and one that was cut off can still arrive.
#[test]
fn an_older_save_does_not_end_kept_edits() {
    let Some(setup) = Setup::new() else { return };
    for was_cut in [false, true] {
        let notes = setup.remote.write("notes.txt", b"one\n");
        let mut window = setup.window();
        window.open(&[&notes]);
        window.insert("older ");
        if was_cut {
            cut_off(&mut window, &setup, Action::Save(None));
        } else {
            window.lose(&setup);
            window.ask_to_save();
        }
        window.insert("newer ");
        assert_eq!(window.keep(), Ok(()));
        let kept = "older newer one\n";
        let mut stored = vec![kept, "one\n"];
        stored.extend(was_cut.then_some("older one\n"));
        stored.sort_unstable();
        assert_eq!(setup.stored(), stored);
        let expected = "Your edits to notes.txt are kept. Save to write them.";
        assert_eq!(window.message() == expected, !was_cut);
        // The user stays, or another question is open.
        window.act(Action::CancelGuard);
        window.come_back(&setup);
        window.saved();
        let there = if was_cut { "older one\n" } else { "one\n" };
        assert_eq!(fs::read_to_string(&notes).unwrap(), there);
        assert_eq!(setup.stored(), stored);
        assert!(window.is_modified() && window.has_kept());
        // ede is killed.
        drop(window);

        let mut window = setup.next_window();
        window.connect();
        assert_eq!(window.text(), kept);
        assert_eq!(window.message(), "Restored your kept edits to notes.txt");
        window.undo();
        assert_eq!(window.text(), there);
        window.local.action(Action::Command(Command::Redo)).unwrap();
        assert_eq!(window.save_result(), SaveResult::Saved);
        assert_eq!(fs::read_to_string(&notes).unwrap(), kept);
        assert_eq!(setup.stored(), [""; 0]);
        let session = window.session();
        window.close_session(session);
        window.close();
    }
}

/// A save that waits goes on when the edits could not be kept after all, and when
/// the user does not wait for that.
#[test]
fn a_save_waits_on_when_nothing_is_kept() {
    use document::IoPoint;
    let Some(setup) = Setup::new() else { return };
    let faults = Arc::new(FailsAt::default());
    for is_cancelled in [false, true] {
        let notes = setup.remote.write("notes.txt", b"one\n");
        let mut window = setup.window_of(Options {
            faults: Some(faults.clone()),
            ..setup.options()
        });
        window.open(&[&notes]);
        window.lose(&setup);
        window.insert("older ");
        window.ask_to_save();
        window.insert("newer ");
        if is_cancelled {
            let tab = window.local.tab.screen.tab.unwrap();
            let quit = After::QuitTab(tab);
            window.act(Action::Guard(quit));
            window.local.action(Action::KeepEdits(quit)).unwrap();
            assert!(window.local.saves.is_empty() && window.local.keeping.is_some());
        } else {
            faults.set(Some(IoPoint::Write));
            window.keep().unwrap_err();
            faults.set(None);
        }
        window.act(Action::CancelGuard);
        assert_eq!(window.local.saves.len(), 1);
        window.come_back(&setup);
        window.saved();
        assert_eq!(fs::read_to_string(&notes).unwrap(), "older one\n");
        assert_eq!(setup.stored(), [""; 0]);
        let session = window.session();
        window.undo();
        window.close_session(session);
        window.close();
    }
}

/// When newer edits could not be kept, the older kept ones still end with the save
/// that waited.
#[test]
fn a_failed_keep_leaves_older_kept_edits_as_they_were() {
    use document::IoPoint;
    let Some(setup) = Setup::new() else { return };
    let faults = Arc::new(FailsAt::default());
    for point in [IoPoint::Write, IoPoint::JournalWrite] {
        let notes = kept(&setup, |_| ());
        let mut window = setup.window_of(Options {
            faults: Some(faults.clone()),
            ..setup.options()
        });
        window.act(Action::SelectSession(window.other_session()));
        window.connect();
        window.lose(&setup);
        window.insert("second ");
        window.ask_to_save();
        window.insert("third ");
        faults.set(Some(point));
        window.keep().unwrap_err();
        faults.set(None);
        assert!(setup.stored().contains(&"mine one\n".into()));
        window.act(Action::CancelGuard);
        window.come_back(&setup);
        window.saved();
        let saved = "second mine one\n";
        assert_eq!(fs::read_to_string(&notes).unwrap(), saved);
        assert_eq!(setup.stored(), [""; 0], "{point:?}");
        assert!(window.is_modified() && !window.has_kept());
        window.undo();
        let session = window.session();
        window.close_session(session);
        window.close();
    }
}

/// With the mark the server has another text than the one that the edits were
/// made to. The user who has undone them and keeps that finds it again.
#[test]
fn undone_edits_are_kept_beside_a_changed_file() {
    let Some(setup) = Setup::new() else { return };
    let notes = kept(&setup, theirs);
    let mut window = setup.next_window();
    window.connect();
    window.lose(&setup);
    window.undo();
    assert!(!window.is_modified());
    window.ask_to_save();
    assert_eq!(window.keep(), Ok(()));
    assert!(window.has_kept());
    window.close();
    setup.remote.server.come_back();

    let mut window = setup.next_window();
    window.connect();
    assert_eq!(window.text(), "one\n");
    let (conflict, _) = window.warned();
    let result = window.result_of(Action::Overwrite(conflict));
    assert_eq!(result, SaveResult::Saved);
    assert_eq!(fs::read_to_string(&notes).unwrap(), "one\n");
    assert_eq!(setup.stored(), [""; 0]);
    window.close();
}

/// A save that was cut off turns out to have written the text that is being kept
/// at that moment. Then nothing is left to keep.
#[test]
fn edits_that_arrive_while_they_are_kept_end() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.insert("mine ");
    cut_off(&mut window, &setup, Action::Save(None));
    let quit = After::QuitTab(window.local.tab.screen.tab.unwrap());
    window.act(Action::Guard(quit));
    window.local.action(Action::KeepEdits(quit)).unwrap();
    // The profile is slower than the server.
    let keeping = window.local.keeping.take();
    assert!(keeping.is_some());
    window.come_back(&setup);
    window.until("not known", |window| !window.is_modified());
    window.local.keeping = keeping;
    window.until("not kept", |window| window.local.keeping.is_none());
    assert_eq!(setup.stored(), [""; 0]);
    assert!(!window.has_kept());
    window.close();
}

/// When the profile can not be written after a save, the user is told, and the
/// kept edits go at the latest when ede is quit.
#[test]
fn kept_edits_that_do_not_go_are_told() {
    use document::IoPoint;
    let Some(setup) = Setup::new() else { return };
    kept(&setup, |_| ());
    let faults = Arc::new(FailsAt::default());
    let mut window = setup.window_of(Options {
        faults: Some(faults.clone()),
        ..setup.options()
    });
    window.act(Action::SelectSession(window.other_session()));
    window.connect();
    window.insert("more ");
    faults.set(Some(IoPoint::JournalWrite));
    assert_eq!(window.save_result(), SaveResult::Saved);
    window.until("not told", |window| {
        let expected = "The old kept edits to notes.txt are still in the profile: ";
        window.message().starts_with(expected)
    });
    assert_eq!(setup.stored(), ["mine one\n", "one\n"]);
    faults.set(None);
    window.act(Action::FinishQuit);
    window.until("does not end", |window| window.local.quit_ready);
    assert_eq!(setup.stored(), [""; 0]);
    window.close();
}

/// A link can be made at the end of a path that was renamed in ede meanwhile. The
/// file that it leads to is another one, and nothing offers to replace it.
#[test]
fn a_link_after_a_rename_leads_elsewhere() {
    let Some(setup) = Setup::new() else { return };
    let (from, to) = (setup.remote.path("a"), setup.remote.path("b"));
    for is_linked in [false, true] {
        let _ = fs::remove_dir_all(&to);
        fs::create_dir(&from).unwrap();
        let notes = from.join("notes.txt");
        fs::write(&notes, "one\n").unwrap();
        let mut window = setup.window();
        window.open(&[&notes]);
        window.lose(&setup);
        window.insert("mine ");
        assert_eq!(window.keep(), Ok(()));
        window.close();
        setup.remote.server.come_back();
        // As another window does it.
        fs::rename(&from, &to).unwrap();
        let mut window = setup.next_window();
        let spellings = vec![(from.clone(), to.clone())];
        let server = Some(web1());
        let change =
            crate::recovery::catalog::registry::Change::RetargetPaths { spellings, server };
        let profile = window.local.shared.as_ref().unwrap().profile();
        let renamed = profile.call(move |registry| transact(registry, change).map(drop));
        renamed.unwrap();
        let there = to.join("notes.txt");
        let other = setup.remote.write("other.txt", b"of somebody else\n");
        fs::remove_file(&there).unwrap();
        if is_linked {
            std::os::unix::fs::symlink(&other, &there).unwrap();
        } else {
            fs::write(&there, "theirs\n").unwrap();
        }
        window.until("not renamed", |window| {
            let tab = window.local.tab.screen.tab.unwrap();
            let row = window.local.tabs.with_id(tab).unwrap().shared.as_ref();
            let path = &row.unwrap().row().kind;
            matches!(path, crate::recovery::catalog::TabKind::Named { path, .. } if *path == there)
        });
        window.connect();
        assert_eq!(window.text(), "mine one\n");
        let (conflict, warning) = window.warned();
        if is_linked {
            assert_eq!(warning.found, Found::Elsewhere);
            let result = window.result_of(Action::Overwrite(conflict));
            assert!(matches!(result, SaveResult::ChangedMeanwhile(..)));
            assert_eq!(fs::read(&other).unwrap(), b"of somebody else\n");
            window.undo();
        } else {
            assert!(matches!(warning.found, Found::File { len: 7, .. }));
            let result = window.result_of(Action::Overwrite(conflict));
            assert_eq!(result, SaveResult::Saved);
            assert_eq!(fs::read(&there).unwrap(), b"mine one\n");
        }
        let session = window.session();
        window.act(Action::SelectSession(window.other_session()));
        window.close_session(session);
        window.close();
    }
}

/// C12: when the edits can not be stored, the user is told why and can try again.
#[test]
fn edits_that_can_not_be_stored_are_not_kept() {
    use document::IoPoint;
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let faults = Arc::new(FailsAt::default());
    let mut window = setup.window_of(Options {
        faults: Some(faults.clone()),
        ..setup.options()
    });
    window.open(&[&notes]);
    window.lose(&setup);
    window.insert("mine ");
    let fails = |window: &mut Window, point| {
        faults.set(Some(point));
        let refused = window.keep().expect_err(&format!("{point:?}"));
        assert!(
            refused.contains("No space left on device"),
            "{point:?}: {refused}"
        );
        faults.set(None);
        assert!(window.is_modified());
    };
    for point in [
        IoPoint::Write,
        IoPoint::Sync,
        IoPoint::DirectorySync,
        IoPoint::JournalWrite,
    ] {
        fails(&mut window, point);
        assert_eq!(setup.stored(), [""; 0], "{point:?}");
        assert!(!window.has_kept(), "{point:?}");
    }
    // The profile has them, but a crash of the computer could undo that. So this
    // is no success either. Another change of the profile can come first.
    while setup.stored().is_empty() {
        fails(&mut window, IoPoint::JournalSync);
    }
    window.until("not told", |window| window.has_kept());
    window.insert("more ");
    assert_eq!(window.keep(), Ok(()));
    assert_eq!(setup.stored(), ["mine more one\n", "one\n"]);
    window.close();
}

/// C12: a stored text that is damaged is not shown, and not deleted.
#[test]
fn damaged_edits_stay_in_the_profile() {
    let Some(setup) = Setup::new() else { return };
    kept(&setup, |_| ());
    let folder = setup.options().root.join("objects");
    for damage in [b"mine onx\n".as_slice(), b"mine", b""] {
        for entry in fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if fs::read(&path).unwrap() != b"one\n" {
                fs::write(&path, damage).unwrap();
            }
        }
        let stored = setup.stored();
        let mut window = setup.next_window();
        window.connect();
        assert_eq!(window.text(), "one\n");
        assert!(!window.is_modified() && window.has_kept());
        let expected = "The kept edits to notes.txt could not be read and were left in the profile";
        assert_eq!(window.message(), expected);
        // Its own edits are saved, and leave them where they are.
        window.insert("x ");
        assert_eq!(window.save_result(), SaveResult::Saved);
        window.undo();
        assert_eq!(window.save_result(), SaveResult::Saved);
        assert_eq!(setup.stored(), stored);
        window.close();
    }

    // Newer ones are worth more than what nobody can read.
    let mut window = setup.next_window();
    window.connect();
    window.lose(&setup);
    window.insert("newer ");
    assert_eq!(window.keep(), Ok(()));
    assert_eq!(setup.stored(), ["newer one\n", "one\n"]);
    window.close();
}

/// C15: two windows bring the same edits back. The first save ends them, and
/// the other one meets what that has written.
#[test]
fn two_windows_bring_the_same_edits_back() {
    let Some(setup) = Setup::new() else { return };
    let notes = kept(&setup, |_| ());
    let (mut one, mut two) = (setup.next_window(), setup.next_window());
    one.connect();
    assert!(two.local.unconnected().is_some());
    two.connect();
    assert_eq!(
        (one.text(), two.text()),
        ("mine one\n".into(), "mine one\n".into())
    );
    one.insert("1 ");
    two.insert("2 ");
    assert_eq!(one.save_result(), SaveResult::Saved);
    assert_eq!(setup.stored(), [""; 0]);
    let text = fs::read_to_string(&notes).unwrap();
    assert_eq!(text, one.text());
    // C22: there is no Overwrite for that.
    let result = two.save_result();
    assert!(matches!(result, SaveResult::Conflict(_)), "{result:?}");
    assert_eq!(fs::read_to_string(&notes).unwrap(), text);
    one.close();
    two.close();
}

/// C15: a window that was there before the edits were kept does not have them. It
/// saves its own text and leaves them.
#[test]
fn a_window_without_the_edits_does_not_end_them() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut one = setup.window();
    one.open(&[&notes]);
    let mut two = setup.next_window();
    two.connect();
    assert_eq!(two.text(), "one\n");
    one.lose(&setup);
    one.insert("mine ");
    assert_eq!(one.keep(), Ok(()));
    one.close();
    let stored = ["mine one\n", "one\n"];
    assert_eq!(setup.stored(), stored);

    two.until("not lost", |window| window.away().is_some());
    // It can not keep its own ones, too: they would take the place of those.
    two.insert("theirs ");
    let refused = Err("Another window has kept edits to this file already".to_owned());
    assert_eq!(two.keep(), refused);
    two.come_back(&setup);
    assert_eq!(two.save_result(), SaveResult::Saved);
    assert_eq!(fs::read(&notes).unwrap(), b"theirs one\n");
    assert_eq!(setup.stored(), stored);
    // Who closes the tab there would discard them.
    let tab = two.local.tab.screen.tab.unwrap();
    two.until("not told", |window| window.has_kept());
    assert_eq!(two.asks_to_close(tab), "kept");
    two.act(Action::CancelGuard);
    two.insert("more ");
    assert_eq!(two.asks_to_close(tab), "unsaved");
    two.act(Action::Discard(After::Close(tab), None));
    assert_eq!(two.question(), "kept");
    two.act(Action::CancelGuard);
    two.close();

    let mut one = setup.next_window();
    one.connect();
    assert_eq!(one.text(), "mine one\n");
    assert!(one.message().contains("changed on web1 meanwhile"));
    let (conflict, _) = one.warned();
    assert_eq!(
        one.result_of(Action::Overwrite(conflict)),
        SaveResult::Saved
    );
    assert_eq!(fs::read(&notes).unwrap(), b"mine one\n");
    assert_eq!(setup.stored(), [""; 0]);
    one.close();
}

/// A tab that another window's edits were kept for shows that they are over once
/// they are.
#[test]
fn a_window_hears_that_kept_edits_ended() {
    let Some(setup) = Setup::new() else { return };
    kept(&setup, |_| ());
    let (mut one, mut two) = (setup.next_window(), setup.next_window());
    assert!(two.has_kept());
    one.connect();
    assert_eq!(one.save_result(), SaveResult::Saved);
    two.until("not told", |window| !window.has_kept());
    let tab = two.local.tab.screen.tab.unwrap();
    assert_eq!(two.asks_to_close(tab), "nothing");
    assert!(!two.local.unconnected().unwrap().has_kept);
    two.act(Action::CancelGuard);
    two.connect();
    assert_eq!(two.text(), "mine one\n");
    assert_eq!(two.message(), "Ready");
    one.close();
    two.close();
}

/// Letters typed in a session that is not connected go nowhere, also when the tab
/// on screen came there with its text.
#[test]
fn a_tab_in_a_waiting_session_takes_no_letters() {
    let Some(setup) = Setup::new() else { return };
    let one = setup.remote.write("one.txt", b"one\n");
    let two = setup.remote.write("two.txt", b"two\n");
    let mut window = setup.window();
    window.open(&[&one]);
    let waits = window.session();
    window.close();
    let mut window = setup.window();
    window.act(Action::SelectSession(waits));
    window.act(Action::NewSession("there".into()));
    window.settled();
    window.open(&[&two]);
    let there = window.session();
    assert_ne!(there, waits);
    window.insert("more ");
    assert_eq!(window.move_to(waits, &["two.txt"]), "");
    let tab = window
        .local
        .tabs
        .iter()
        .find(|tab| &*tab.label == "two.txt");
    let tab = tab.unwrap().id;
    window.act(Action::SelectSession(waits));
    window.act(Action::Switch(tab));
    assert_eq!(window.local.tab.screen.tab, Some(tab));
    let is_loaded = |window: &Window| window.local.tab.screen.document.is_some();
    assert!(is_loaded(&window) && window.local.unconnected().is_some());
    for action in [
        Action::Insert("x".into()),
        Action::Command(Command::Backspace),
        Action::Command(Command::Undo),
        Action::Command(Command::Newline),
    ] {
        window.act(action);
    }
    window.connect();
    assert_eq!(window.text(), "more two\n");
    window.close();
}

/// A Save As that was cut off is no save of the file of the tab. What is kept is
/// for that.
#[test]
fn edits_are_kept_beside_a_save_as() {
    for at in [Step::Create, Step::Swap, Step::Confirm] {
        let Some(setup) = Setup::new() else { return };
        let notes = setup.remote.write("notes.txt", b"one\n");
        let named = setup.remote.path("named.txt");
        let mut window = setup.window();
        window.open(&[&notes]);
        window.insert("mine ");
        cut_off_at(&mut window, &setup, at, Action::Save(Some(named.clone())));
        assert_eq!(window.keep(), Ok(()), "{at:?}");
        assert_eq!(setup.stored(), ["mine one\n", "one\n"], "{at:?}");
        window.close();
        setup.remote.server.come_back();
        let mut window = setup.next_window();
        window.connect();
        assert_eq!(window.tabs(), ["notes.txt"], "{at:?}");
        assert_eq!(window.text(), "mine one\n", "{at:?}");
        assert_eq!(window.save_result(), SaveResult::Saved, "{at:?}");
        assert_eq!(fs::read(&notes).unwrap(), b"mine one\n");
        assert_eq!(setup.stored(), [""; 0]);
        window.close();
    }
}

/// Keep Edits pressed while a save still runs waits for its end: only then it is
/// clear which text the server can have.
#[test]
fn keeping_waits_for_a_save_that_runs() {
    for arrives in [true, false] {
        let Some(setup) = Setup::new() else { return };
        let notes = setup.remote.write("notes.txt", b"one\n");
        let mut window = setup.window();
        window.open(&[&notes]);
        window.insert("mine ");
        let files = window.connections.hold(&web1()).files().unwrap();
        let (go, waits) = mpsc::channel::<()>();
        let waits = std::sync::Mutex::new(waits);
        let cut = files.clone();
        files.at_each_step(move |step| {
            if step == Step::Swap {
                let _ = waits.lock().unwrap().recv_timeout(Duration::from_secs(5));
                if !arrives {
                    cut.cut();
                }
            }
            Ok(())
        });
        window.ask_to_save();
        let tab = window.tab("notes.txt");
        let after = After::QuitTab(tab);
        window.act(Action::KeepEdits(after));
        window.local.poll_background();
        assert!(window.local.waiting_guard.is_some() && window.local.keeping.is_none());
        assert_eq!(setup.stored(), [""; 0]);
        window.inbox.try_iter().count();
        go.send(()).unwrap();
        assert_eq!(window.question(), "nothing", "{arrives}");
        if arrives {
            assert_eq!(setup.stored(), [""; 0]);
            assert_eq!(fs::read(&notes).unwrap(), b"mine one\n");
        } else {
            assert_eq!(setup.stored(), ["mine one\n", "one\n"]);
        }
        window.close();
    }
}

impl Window {
    /// Save, and return what the user is warned about.
    #[track_caller]
    fn warned(&mut self) -> (NamedConflict, document::Warning) {
        match self.save_result() {
            SaveResult::ChangedMeanwhile(conflict, warning) => (conflict, (*warning).clone()),
            result => panic!("{result:?}: {}", self.message()),
        }
    }
}

/// The other party has changed the text and the permissions.
fn theirs(path: &Path) {
    fs::write(path, "theirs\n").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o640)).unwrap();
}

/// C19 and C22: Overwrite puts the text over the changed file, and then the tab
/// is one like any other.
#[test]
fn an_overwrite_replaces_the_changed_file() {
    let Some(setup) = Setup::new() else { return };
    let notes = kept(&setup, theirs);
    let mut window = setup.next_window();
    window.connect();
    let (conflict, warning) = window.warned();
    assert!(!warning.again);
    let expected = "notes.txt changed on web1 while your edits were kept. Your edits are still in \
                    this Tab.";
    assert_eq!(window.message(), expected);
    // The user goes on typing first.
    window.insert("more ");
    let conflict = NamedConflict {
        revision: window.warned().0.revision,
        ..conflict
    };
    assert_eq!(
        window.result_of(Action::Overwrite(conflict)),
        SaveResult::Saved
    );
    let expected = "Saved notes.txt to web1 over the changed file";
    assert_eq!(window.message(), expected);
    let text = window.text();
    assert_eq!(fs::read_to_string(&notes).unwrap(), text);
    let mode = fs::metadata(&notes).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o640);
    assert_eq!(setup.remote.names(), ["notes.txt"]);
    assert!(!window.is_modified() && !window.has_kept());
    assert_eq!(setup.stored(), [""; 0]);
    window.undo();
    window.undo();
    assert_eq!(window.text(), "one\n");
    assert!(window.is_modified());
    window.local.action(Action::Command(Command::Redo)).unwrap();
    // A later conflict is one like any other.
    fs::write(&notes, "theirs again\n").unwrap();
    let result = window.save_result();
    assert!(matches!(result, SaveResult::Conflict(_)), "{result:?}");
    window.close();
    let mut window = setup.next_window();
    window.connect();
    assert_eq!(window.text(), "theirs again\n");
    window.close();
}

/// C20: only what the user was told about is replaced.
#[test]
fn an_overwrite_asks_again_about_another_file() {
    let Some(setup) = Setup::new() else { return };
    let notes = kept(&setup, theirs);
    let mut window = setup.next_window();
    window.connect();
    // Somebody changes it between the restore and the save.
    fs::write(&notes, "second\n").unwrap();
    let (conflict, warning) = window.warned();
    assert!(warning.again);
    assert_eq!(
        window.message(),
        "notes.txt changed again on web1. Your edits are still in this Tab."
    );
    fs::write(&notes, "the third\n").unwrap();
    let result = window.result_of(Action::Overwrite(conflict));
    let SaveResult::ChangedMeanwhile(conflict, warning) = result else {
        panic!("{result:?}");
    };
    assert!(warning.again && matches!(warning.found, Found::File { len: 10, .. }));
    assert_eq!(fs::read(&notes).unwrap(), b"the third\n");
    assert_eq!(setup.remote.names(), ["notes.txt"]);
    fs::remove_file(&notes).unwrap();
    let result = window.result_of(Action::Overwrite(conflict));
    let SaveResult::ChangedMeanwhile(_, warning) = result else {
        panic!("{result:?}");
    };
    assert_eq!(warning.found, Found::Gone);
    assert_eq!(setup.remote.names(), [""; 0]);
    fs::write(&notes, "back\n").unwrap();
    let (conflict, warning) = window.warned();
    assert!(matches!(warning.found, Found::File { len: 5, .. }));
    assert_eq!(
        window.result_of(Action::Overwrite(conflict)),
        SaveResult::Saved
    );
    assert_eq!(fs::read(&notes).unwrap(), b"mine one\n");
    window.close();
}

/// C20: two saves in a row can find two versions, while the user sees the dialog
/// of the first one. Its button is not for the second.
#[test]
fn an_overwrite_is_for_the_warning_that_was_seen() {
    let Some(setup) = Setup::new() else { return };
    let notes = kept(&setup, theirs);
    let mut window = setup.next_window();
    window.connect();
    let (first, _) = window.warned();
    let (same, _) = window.warned();
    assert_eq!(first, same);
    fs::write(&notes, "their second\n").unwrap();
    let (second, _) = window.warned();
    assert_ne!(first, second);
    let result = window.result_of(Action::Overwrite(first));
    let SaveResult::ChangedMeanwhile(third, warning) = result else {
        panic!("{result:?}");
    };
    assert!(warning.again && matches!(warning.found, Found::File { len: 13, .. }));
    assert_eq!(fs::read(&notes).unwrap(), b"their second\n");
    assert_eq!(third, second);
    let result = window.result_of(Action::Overwrite(third));
    assert_eq!(result, SaveResult::Saved);
    assert_eq!(fs::read(&notes).unwrap(), b"mine one\n");
    window.close();
}

/// C21: an Overwrite is for the moment of the press. When its server is away, or
/// goes before the swap, it does not happen later.
#[test]
fn an_overwrite_does_not_wait() {
    let did_not = "Overwrite of notes.txt did not happen: web1 is not connected. Save again when \
                   it is back.";
    for at in [
        None,
        Some(Step::Same),
        Some(Step::Write),
        Some(Step::SameAgain),
    ] {
        let Some(setup) = Setup::new() else { return };
        let notes = kept(&setup, theirs);
        let mut window = setup.next_window();
        window.connect();
        let (conflict, _) = window.warned();
        window.results();
        let overwrite = Action::Overwrite(conflict);
        match at {
            None => {
                window.lose(&setup);
                window.act(overwrite);
            }
            Some(at) => cut_off_at(&mut window, &setup, at, overwrite),
        }
        assert_eq!(window.message(), did_not, "{at:?}");
        assert!(window.local.saves.is_empty(), "{at:?}");
        assert_eq!(window.results()[0].1, SaveResult::Cancelled, "{at:?}");
        window.come_back(&setup);
        window.connections.pass(Duration::from_secs(120));
        for _ in 0..50 {
            window.local.poll_background();
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(fs::read(&notes).unwrap(), b"theirs\n", "{at:?}");
        assert_eq!(setup.remote.names(), ["notes.txt"], "{at:?}");
        assert!(window.is_modified() && window.has_kept(), "{at:?}");
        assert_eq!(setup.stored(), ["mine one\n", "one\n"], "{at:?}");
        // A plain save waits, and then asks.
        let (conflict, warning) = window.warned();
        assert!(!warning.again, "{at:?}");
        assert_eq!(
            window.result_of(Action::Overwrite(conflict)),
            SaveResult::Saved
        );
        window.close();
    }
}

/// C21: nobody knows whether an Overwrite that was cut off at its swap has
/// happened, until its server is back.
#[test]
fn an_overwrite_that_was_cut_off_is_checked() {
    for (at, changed) in [
        (Step::Confirm, false),
        (Step::Swap, false),
        (Step::Swap, true),
    ] {
        for quits in [false, true] {
            let what = format!("{at:?} {changed} {quits}");
            let Some(setup) = Setup::new() else { return };
            let notes = kept(&setup, theirs);
            let mut window = setup.next_window();
            window.connect();
            let (conflict, _) = window.warned();
            window.results();
            cut_off_at(&mut window, &setup, at, Action::Overwrite(conflict));
            window.local.poll_background();
            let waits = "Save of notes.txt was cut off. ede checks it when web1 is back.";
            assert_eq!(window.message(), waits, "{what}");
            if changed {
                fs::write(&notes, "other\n").unwrap();
            }
            if quits {
                assert_eq!(window.keep(), Ok(()), "{what}");
                window.close();
                setup.remote.server.come_back();
                window = setup.next_window();
                window.connect();
                let happened = at == Step::Confirm;
                assert_eq!(window.is_modified(), !happened, "{what}");
                assert_eq!(setup.stored().is_empty(), happened, "{what}");
                assert!(
                    happened || window.message().contains("Save asks before"),
                    "{what}"
                );
                window.close();
                continue;
            }
            window.come_back(&setup);
            window.saved();
            let mut results = window.results();
            assert_eq!(results.len(), 1, "{what}: {results:?}");
            let result = results.pop().unwrap().1;
            let there = fs::read_to_string(&notes).unwrap();
            match (at, changed) {
                (Step::Confirm, _) => {
                    assert_eq!(result, SaveResult::Saved);
                    let expected = "Saved notes.txt to web1 over the changed file";
                    assert_eq!(window.message(), expected);
                    assert_eq!(there, "mine one\n");
                    assert_eq!(setup.stored(), [""; 0]);
                }
                (_, false) => {
                    assert_eq!(result, SaveResult::Cancelled);
                    let expected =
                        "Overwrite of notes.txt did not happen. Save again to be asked again.";
                    assert_eq!(window.message(), expected);
                    assert_eq!(there, "theirs\n");
                }
                (_, true) => {
                    assert!(
                        matches!(result, SaveResult::ChangedMeanwhile(..)),
                        "{result:?}"
                    );
                    assert_eq!(there, "other\n");
                }
            }
            window.close();
        }
    }
}

/// C22 and C23: who has the mark, and until when.
#[test]
fn the_mark_is_each_windows_own() {
    let Some(setup) = Setup::new() else { return };
    let notes = kept(&setup, theirs);
    let (mut one, mut two) = (setup.next_window(), setup.next_window());
    one.connect();
    two.connect();
    // Without a text of its own the tab would get that of the first window.
    two.insert("2 ");
    let (conflict, _) = one.warned();
    assert_eq!(
        one.result_of(Action::Overwrite(conflict)),
        SaveResult::Saved
    );
    assert_eq!(setup.stored(), [""; 0]);
    let (conflict, warning) = two.warned();
    assert!(warning.again && matches!(warning.found, Found::File { len: 9, .. }));
    two.insert("3 ");
    let conflict = NamedConflict {
        revision: two.warned().0.revision,
        ..conflict
    };
    assert_eq!(
        two.result_of(Action::Overwrite(conflict)),
        SaveResult::Saved
    );
    assert_eq!(fs::read_to_string(&notes).unwrap(), two.text());
    one.close();
    two.close();
}

/// C23: Replace All changes the text of a tab, and nothing about the question.
#[test]
fn replace_all_keeps_the_mark() {
    let Some(setup) = Setup::new() else { return };
    let notes = kept(&setup, theirs);
    let mut window = setup.next_window();
    window.connect();
    for operation in [Operation::First, Operation::ReplaceAll] {
        let mut action = search("one", false);
        if let Action::Search(request) = &mut action {
            request.operation = operation;
            request.replacement = "1".into();
        }
        window.act(action);
        window.until("no end", |window| !window.local.search.busy());
    }
    assert_eq!(window.text(), "mine 1\n");
    let (conflict, _) = window.warned();
    let result = window.result_of(Action::Overwrite(conflict));
    assert_eq!(result, SaveResult::Saved);
    assert_eq!(fs::read(&notes).unwrap(), b"mine 1\n");
    window.close();
}

/// C23: a tab that has to ask is not read again from its server, also not when
/// its text is that of the base.
#[test]
fn a_marked_tab_is_not_refreshed() {
    let Some(setup) = Setup::new() else { return };
    let notes = kept(&setup, theirs);
    let mut window = setup.next_window();
    window.connect();
    window.undo();
    assert!(!window.is_modified());
    assert_eq!(window.local.watched_server_file().len(), 0);
    // Save asks there as well.
    let (conflict, _) = window.warned();
    assert_eq!(window.text(), "one\n");
    window.local.action(Action::Command(Command::Redo)).unwrap();
    assert_eq!(window.text(), "mine one\n");
    // Its copy under another name ends the mark and the kept edits.
    let named = setup.remote.path("named.txt");
    assert_eq!(
        window.result_of(Action::Save(Some(named.clone()))),
        SaveResult::Saved
    );
    let _ = conflict;
    assert_eq!(setup.stored(), [""; 0]);
    assert_eq!(fs::read(&notes).unwrap(), b"theirs\n");
    window.insert("x ");
    assert_eq!(window.save_result(), SaveResult::Saved);
    assert_eq!(window.local.watched_server_file().len(), 1);
    window.close();
}
