//! Save All and Keep All in a session on a server.

use super::*;
use crate::{
    editor::{SaveAllReport, save_all::tests::labels},
    test_support::FailsAt,
};

mod random;
mod taken_back;

impl Setup {
    /// Files of the server with their name as text, open in `window` and edited.
    fn edited(&self, window: &mut Window, names: &[&str]) -> Vec<PathBuf> {
        let write = |name: &&str| self.remote.write(name, name.as_bytes());
        let paths: Vec<_> = names.iter().map(write).collect();
        for path in &paths {
            window.open(&[path]);
            window.insert("mine ");
        }
        paths
    }
}

/// What the window was told about a question.
#[derive(Debug, PartialEq)]
pub(super) enum Heard {
    Question(Option<usize>),
    NotKept(String),
    GoesOn,
    LetGo,
}

impl Window {
    #[track_caller]
    fn save_all(&mut self) -> Arc<SaveAllReport> {
        self.inbox.try_iter().for_each(drop);
        self.act(Action::SaveAll);
        self.report()
    }

    #[track_caller]
    fn report(&mut self) -> Arc<SaveAllReport> {
        let mut found = None;
        self.until("Save All did not end", |window| {
            found = window.inbox.try_iter().find_map(|event| match event {
                Event::SavedAll(None, report) => Some(report),
                Event::Saved(tab, ..) => panic!("told about {tab:?} alone"),
                _ => None,
            });
            found.is_some()
        });
        found.unwrap()
    }

    /// Do this for the question about a tab, and wait for the next one or its end.
    #[track_caller]
    pub(super) fn hear(&mut self, action: Action) -> Heard {
        self.inbox.try_iter().for_each(drop);
        self.act(action);
        self.heard()
    }

    #[track_caller]
    pub(super) fn heard(&mut self) -> Heard {
        let mut heard = None;
        let mut offer = None;
        self.until("no answer", |window| {
            for event in window.inbox.try_iter() {
                heard = Some(match event {
                    Event::Unsaved(_, _, unsaved) => {
                        let offers = unsaved.buttons.for_all && unsaved.files > 0;
                        offer = offers.then_some(unsaved.files);
                        continue;
                    }
                    Event::Guard(_, _, true) => Heard::Question(offer.take()),
                    Event::NotKept(_, _, reason) => Heard::NotKept(reason),
                    Event::Guard(_, _, false) | Event::Proceed(..) | Event::QuitTabs(..) => {
                        Heard::GoesOn
                    }
                    Event::GuardSaveStopped(_) => Heard::LetGo,
                    _ => continue,
                });
            }
            heard.is_some()
        });
        heard.unwrap()
    }

    /// The connection is lost as this save, counted from now, replaces its file.
    fn cut_at(&mut self, save: usize) {
        self.cut_at_step(save, Step::Swap);
    }

    fn cut_at_step(&mut self, save: usize, at: Step) {
        let files = self.connections.hold(&web1()).files().unwrap();
        let cut = files.clone();
        let saves = AtomicUsize::new(0);
        files.at_each_step(move |step| {
            if step == at && saves.fetch_add(1, Ordering::Relaxed) + 1 == save {
                cut.cut();
            }
            Ok(())
        });
    }

    fn waits_for(&mut self) -> Option<String> {
        self.local.poll_background();
        let progress = self.local.save_all_progress()?;
        progress.waits_for.map(|name| name.to_string())
    }
}

/// C12: the files of a server are saved there. A drop in between damages none of
/// them, and Save All goes on when the server is back.
#[test]
fn save_all_goes_on_after_a_drop() {
    let Some(setup) = Setup::new() else { return };
    let mut window = setup.window();
    let names: Vec<_> = (0..20).map(|at| format!("{at}.txt")).collect();
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    let paths = setup.edited(&mut window, &names);
    let report = window.save_all();
    assert_eq!((report.saved, report.left.len()), (20, 0));
    assert_eq!(report.server.as_deref(), Some("web1"));
    for (name, path) in names.iter().zip(&paths) {
        assert_eq!(fs::read_to_string(path).unwrap(), format!("mine {name}"));
        window.act(Action::Switch(window.tab(name)));
        window.insert("again ");
    }

    // It is cut while the save of the fourth file replaces that.
    window.cut_at(4);
    window.inbox.try_iter().for_each(drop);
    window.act(Action::SaveAll);
    window.until("not cut", |window| window.away().is_some());
    setup.remote.server.go();
    window.until("it does not wait", |window| window.waits_for().is_some());
    assert_eq!(window.waits_for().as_deref(), Some("web1"));
    for (name, path) in names.iter().zip(&paths) {
        let text = fs::read_to_string(path).unwrap();
        let whole = [format!("mine {name}"), format!("again mine {name}")];
        let whole = whole.map(|text| text.replace("again mine ", "mine again "));
        assert!(whole.contains(&text), "{text}");
    }
    // Nothing stops it as long as it waits.
    window.act(Action::StopSaveAll);
    window.come_back(&setup);
    let report = window.report();
    assert_eq!((report.saved, report.stopped), (20, None), "{report:?}");
    for (name, path) in names.iter().zip(&paths) {
        let text = fs::read_to_string(path).unwrap();
        assert_eq!(text, format!("mine again {name}"));
    }
    window.close();
}

/// C12: a text without a file whose Save As waits for the server is one of the files.
/// Its file gets what was typed since, as after a Save.
#[test]
fn save_all_gives_a_save_as_that_waits_the_newest_text() {
    let Some(setup) = Setup::new() else { return };
    let mut window = setup.window();
    window.open(&[&setup.remote.write("notes.txt", b"one\n")]);
    window.lose(&setup);
    window.act(Action::New);
    window.insert("first ");
    let new = setup.remote.path("new.txt");
    window.act(Action::Save(Some(new.clone())));
    window.local.poll_background();
    assert_eq!(window.message(), "Save of new.txt waits for web1");

    window.insert("second ");
    window.inbox.try_iter().for_each(drop);
    window.act(Action::SaveAll);
    window.until("it does not wait", |window| window.waits_for().is_some());
    window.come_back(&setup);
    let report = window.report();
    assert_eq!((report.saved, report.left.len()), (1, 0), "{report:?}");
    assert!(report.unnamed.is_empty(), "{report:?}");
    assert_eq!(fs::read_to_string(&new).unwrap(), "first second ");
    assert!(!window.local.tab.screen.modified);
    window.close();
}

/// C12: a close that asks for it does not wait for a server that is away. The
/// saves do.
#[test]
fn a_close_does_not_wait_for_save_all_without_a_server() {
    let Some(setup) = Setup::new() else { return };
    let mut window = setup.window();
    let paths = setup.edited(&mut window, &["a.txt", "b.txt"]);
    window.lose(&setup);
    let after = After::CloseSession(window.tab("a.txt"));
    assert_eq!(window.hear(Action::Guard(after)), Heard::Question(Some(2)));
    assert_eq!(window.hear(Action::SaveAllGuard(after)), Heard::LetGo);
    assert_eq!(window.waits_for().as_deref(), Some("web1"));
    window.come_back(&setup);
    assert_eq!(window.report().saved, 2);
    for (path, text) in paths.iter().zip(["mine a.txt", "mine b.txt"]) {
        assert_eq!(fs::read_to_string(path).unwrap(), text);
    }
    window.close();
}

/// C12, C13: the server goes away while Quit has all saved. The user is asked
/// again, and Keep All keeps what is not saved.
#[test]
fn quit_asks_again_when_the_server_goes_away() {
    let Some(setup) = Setup::new() else { return };
    let mut window = setup.window();
    let paths = setup.edited(&mut window, &["a.txt", "b.txt", "c.txt"]);
    window.cut_at(2);
    let [a, b, c] = ["a.txt", "b.txt", "c.txt"].map(|name| After::QuitTab(window.tab(name)));
    window.hear(Action::Guard(After::Quit));
    assert_eq!(window.hear(Action::Guard(a)), Heard::Question(Some(3)));
    window.inbox.try_iter().for_each(drop);
    window.act(Action::SaveAllGuard(a));
    window.until("not cut", |window| window.away().is_some());
    setup.remote.server.go();
    // The file that the question is about is saved.
    assert_eq!(window.heard(), Heard::GoesOn);
    assert_eq!(fs::read_to_string(&paths[0]).unwrap(), "mine a.txt");
    assert_eq!(window.hear(Action::Guard(b)), Heard::Question(Some(2)));
    assert_eq!(window.hear(Action::KeepAllEdits(b)), Heard::GoesOn);
    assert_eq!(window.hear(Action::Guard(c)), Heard::GoesOn);
    assert_eq!(
        setup.stored_texts(),
        ["b.txt", "c.txt", "mine b.txt", "mine c.txt"]
    );
    // That of `b` was cut off. ede looks at the file when the server is back.
    let waiting: Vec<_> = window.local.saves.iter().map(|save| save.tab).collect();
    assert_eq!(waiting, [window.tab("b.txt")]);
    window.close();
}

/// A save that was given up is looked for before the next one. When the server goes away
/// between the two, Save All waits for it as at any other time, and Quit asks again.
#[test]
fn save_all_waits_for_a_server_that_goes_away_after_a_look() {
    for at_quit in [false, true] {
        let Some(setup) = Setup::new() else { return };
        let mut window = setup.window();
        let path = setup.edited(&mut window, &["a.txt"]).remove(0);
        cut_off_at(&mut window, &setup, Step::Confirm, Action::Save(None));
        give_up(&mut window, "a.txt", || {});
        window.come_back(&setup);
        window.saved();
        window.insert("more ");
        // The look is over when the save compares the file.
        window.cut_at_step(1, Step::Same);
        let after = After::QuitTab(window.tab("a.txt"));
        if at_quit {
            window.hear(Action::Guard(After::Quit));
            let asked = window.hear(Action::Guard(after));
            assert!(matches!(asked, Heard::Question(_)), "{asked:?}");
            window.act(Action::SaveAllGuard(after));
        } else {
            window.inbox.try_iter().for_each(drop);
            window.act(Action::SaveAll);
        }
        window.until("not cut", |window| window.away().is_some());
        setup.remote.server.go();
        assert_eq!(fs::read_to_string(&path).unwrap(), "mine a.txt");
        if at_quit {
            let asked = window.heard();
            assert!(matches!(asked, Heard::Question(_)), "{asked:?}");
            window.act(Action::CancelGuard);
        } else {
            window.until("it does not wait", |window| window.waits_for().is_some());
        }
        window.come_back(&setup);
        if at_quit {
            // That question has ended Save All, and not the save that waits.
            window.saved();
        } else {
            assert_eq!(window.report().saved, 1);
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), "mine more a.txt");
        window.close();
    }
}

/// A tab can be saved once more while Save All saves it, or can wait with a save that was cut
/// off. When the server goes away between the two saves, Save All waits for the second one,
/// says so, and does not hold up a close.
#[test]
fn save_all_waits_for_each_save_of_a_tab() {
    for was_cut in [false, true] {
        let what = format!("cut off before: {was_cut}");
        let Some(setup) = Setup::new() else { return };
        let mut window = setup.window();
        let path = setup.edited(&mut window, &["a.txt"]).remove(0);
        if was_cut {
            cut_off_at(&mut window, &setup, Step::Confirm, Action::Save(None));
            window.insert("more ");
            let ends = Ends::of(&window);
            window.inbox.try_iter().for_each(drop);
            window.act(Action::SaveAll);
            setup.remote.server.come_back();
            // ede knows what became of the first one when the second compares the file.
            ends.at(Step::Same, End::Network);
        } else {
            let files = window.files();
            let (cut, swaps) = (files.clone(), AtomicUsize::new(0));
            let is_asked = Arc::new(AtomicBool::new(false));
            let goes_on = is_asked.clone();
            files.at_each_step(move |step| {
                if step == Step::Swap {
                    while !goes_on.load(Ordering::Acquire) {
                        thread::sleep(Duration::from_millis(1));
                    }
                    if swaps.fetch_add(1, Ordering::Relaxed) == 1 {
                        cut.cut();
                    }
                }
                Ok(())
            });
            window.inbox.try_iter().for_each(drop);
            window.act(Action::SaveAll);
            window.until("not saving", |window| window.local.saving.is_some());
            window.insert("more ");
            window.ask_to_save();
            is_asked.store(true, Ordering::Release);
        }
        window.is_cut();
        setup.remote.server.go();
        assert_eq!(fs::read_to_string(&path).unwrap(), "mine a.txt", "{what}");
        window.until("it does not wait", |window| window.waits_for().is_some());
        assert_eq!(window.survey(window.session()).blockers, [""; 0], "{what}");
        window.act(Action::CancelGuard);
        window.come_back(&setup);
        let report = window.report();
        assert_eq!(
            (report.saved, report.left.len()),
            (1, 0),
            "{what}: {report:?}"
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "mine more a.txt",
            "{what}"
        );
        window.close();
    }
}

impl Setup {
    /// The texts in the recovery store, sorted.
    fn stored_texts(&self) -> Vec<String> {
        let folder = self.options().root.join("objects");
        let read = |entry: io::Result<fs::DirEntry>| fs::read_to_string(entry.unwrap().path());
        let mut texts: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| read(entry).unwrap())
            .collect();
        texts.sort();
        texts
    }
}

const FIVE: [&str; 5] = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"];

/// C13, C14: one answer keeps the edits of five files. They come back, and Save
/// All loads and saves them, but not over a file that changed meanwhile.
#[test]
fn keep_all_keeps_the_edits_of_a_session() {
    let Some(setup) = Setup::new() else { return };
    let mut window = setup.window();
    let paths = setup.edited(&mut window, &FIVE);
    window.lose(&setup);
    let after = FIVE.map(|name| After::QuitTab(window.tab(name)));
    window.hear(Action::Guard(After::Quit));
    assert_eq!(
        window.hear(Action::Guard(after[0])),
        Heard::Question(Some(5))
    );
    assert_eq!(window.hear(Action::KeepAllEdits(after[0])), Heard::GoesOn);
    for after in &after[1..] {
        assert_eq!(window.hear(Action::Guard(*after)), Heard::GoesOn);
    }
    assert_eq!(setup.stored_texts().len(), 10);
    window.close();
    setup.remote.server.come_back();
    fs::write(&paths[2], "theirs").unwrap();

    let mut window = setup.window();
    if window.local.session_server().is_none() {
        window.act(Action::SelectSession(window.other_session()));
    }
    window.connect();
    let report = window.save_all();
    assert_eq!(report.saved, 4, "{report:?}");
    assert_eq!(labels(&report.left), ["c.txt: changed on web1"]);
    for (name, path) in FIVE.iter().zip(&paths) {
        let expected = match *name {
            "c.txt" => "theirs".into(),
            _ => format!("mine {name}"),
        };
        assert_eq!(fs::read_to_string(path).unwrap(), expected);
    }
    assert_eq!(setup.stored_texts(), ["c.txt", "mine c.txt"]);
    window.close();
}

/// C13: Keep All is for one session. The files of another one on the same server
/// are asked about.
#[test]
fn keep_all_is_for_one_session() {
    let Some(setup) = Setup::new() else { return };
    let mut window = setup.window();
    setup.edited(&mut window, &["a.txt", "b.txt"]);
    let first = window.session();
    window.act(Action::SelectSession(window.other_session()));
    window.act(Action::NewSession("there".into()));
    window.settled();
    setup.edited(&mut window, &["c.txt", "d.txt"]);
    let [c, d] = ["c.txt", "d.txt"].map(|name| After::QuitTab(window.tab(name)));
    assert_ne!(window.session(), first);
    window.act(Action::SelectSession(first));
    let [a, b] = ["a.txt", "b.txt"].map(|name| After::QuitTab(window.tab(name)));
    window.lose(&setup);
    window.hear(Action::Guard(After::Quit));
    assert_eq!(window.hear(Action::Guard(a)), Heard::Question(Some(2)));
    assert_eq!(window.hear(Action::KeepAllEdits(a)), Heard::GoesOn);
    assert_eq!(window.hear(Action::Guard(b)), Heard::GoesOn);
    assert_eq!(window.hear(Action::Guard(c)), Heard::Question(Some(2)));
    assert_eq!(window.hear(Action::KeepEdits(c)), Heard::GoesOn);
    assert_eq!(window.hear(Action::Guard(d)), Heard::Question(Some(1)));
    assert_eq!(setup.stored_texts().len(), 6);
    window.close();
}

/// C13: edits that can not be kept are asked about with the reason, and so are
/// those after them. So is a file whose server is back.
#[test]
fn keep_all_ends_with_a_failure_or_a_connection() {
    for fails in [true, false] {
        let Some(setup) = Setup::new() else { return };
        let faults = Arc::new(FailsAt::default());
        let mut window = setup.window_of(Options {
            faults: Some(faults.clone()),
            ..setup.options()
        });
        let paths = setup.edited(&mut window, &["a.txt", "b.txt", "c.txt"]);
        window.lose(&setup);
        let [a, b, c] = ["a.txt", "b.txt", "c.txt"].map(|name| After::QuitTab(window.tab(name)));
        window.hear(Action::Guard(After::Quit));
        assert_eq!(window.hear(Action::Guard(a)), Heard::Question(Some(3)));
        assert_eq!(window.hear(Action::KeepAllEdits(a)), Heard::GoesOn);
        if fails {
            faults.set(Some(crate::document::IoPoint::Write));
            let heard = window.hear(Action::Guard(b));
            let Heard::NotKept(reason) = heard else {
                panic!("{heard:?}");
            };
            assert!(reason.contains("No space left on device"), "{reason}");
            faults.set(None);
            assert_eq!(window.hear(Action::KeepEdits(b)), Heard::GoesOn);
            assert_eq!(window.hear(Action::Guard(c)), Heard::Question(Some(1)));
        } else {
            window.come_back(&setup);
            assert_eq!(window.hear(Action::Guard(b)), Heard::Question(Some(2)));
            assert_eq!(window.hear(Action::SaveAllGuard(b)), Heard::GoesOn);
            assert_eq!(window.hear(Action::Guard(c)), Heard::GoesOn);
            assert_eq!(fs::read_to_string(&paths[0]).unwrap(), "a.txt");
            assert_eq!(fs::read_to_string(&paths[2]).unwrap(), "mine c.txt");
        }
        window.close();
    }
}
