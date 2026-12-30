//! A Save All beside a question that is answered, fails or is taken back, and edits
//! that were kept earlier.

use super::*;
use crate::editor::shared::{CloseChoice, CloseCommand};

const THREE: [&str; 3] = ["a.txt", "b.txt", "c.txt"];

impl Setup {
    /// The edits of `k.txt` were kept in an earlier quit, and the first of `others`
    /// is on screen, connected. Its paths, that of `k.txt` last.
    fn kept_beside(&self, others: &[&str]) -> (Window, Vec<PathBuf>) {
        let mut window = self.window();
        let paths = self.edited(&mut window, &[others, &["k.txt"]].concat());
        for name in others {
            window.act(Action::Switch(window.tab(name)));
            window.save(None);
        }
        window.lose(self);
        let k = After::QuitTab(window.tab("k.txt"));
        window.hear(Action::Guard(After::Quit));
        assert_eq!(window.hear(Action::Guard(k)), Heard::Question(None));
        assert_eq!(window.hear(Action::KeepEdits(k)), Heard::GoesOn);
        window.close();
        self.remote.server.come_back();
        (self.window(), paths)
    }
}

impl Setup {
    /// The kept edits of `k.txt` can not be read any more.
    fn damage_kept_edits(&self) {
        let objects = self.options().root.join("objects");
        for entry in fs::read_dir(objects).unwrap() {
            let path = entry.unwrap().path();
            if fs::read_to_string(&path).unwrap() == "mine k.txt" {
                fs::write(&path, "damaged!!!").unwrap();
            }
        }
    }
}

impl Window {
    /// Show and connect the session on the server.
    fn connect_there(&mut self) {
        if self.local.session_server().is_none() {
            self.act(Action::SelectSession(self.other_session()));
        }
        self.connect();
    }

    fn show(&mut self, name: &str) {
        self.act(Action::Switch(self.tab(name)));
        self.settled();
    }

    fn has_changes(&self, name: &str) -> bool {
        let state = self.local.state(self.tab(name)).unwrap();
        state.screen.modified
    }

    /// The Save All waits for the server, with a save in the queue.
    fn wait_with(&mut self, setup: &Setup, names: &[&str]) -> Vec<PathBuf> {
        let paths = self.begin_to_wait(setup, names);
        self.until("not queued", |window| !window.local.saves.is_empty());
        paths
    }

    /// The Save All waits for the server, and has not queued a save yet.
    fn begin_to_wait(&mut self, setup: &Setup, names: &[&str]) -> Vec<PathBuf> {
        let paths = setup.edited(self, names);
        self.lose(setup);
        self.act(Action::Switch(self.tab(names[0])));
        self.act(Action::SaveAll);
        assert!(self.local.saves.is_empty());
        paths
    }

    /// Save All until the connection is cut in save number `save`.
    fn save_all_until_cut(&mut self, setup: &Setup, save: usize) {
        self.cut_at(save);
        self.act(Action::SaveAll);
        self.until("not cut", |window| window.away().is_some());
        setup.remote.server.go();
        self.until("does not wait", |window| window.waits_for().is_some());
    }

    /// Close the session on screen. Returns the plan and what is heard first.
    fn begin_close(&mut self) -> (u64, Heard) {
        let session = self.session();
        self.inbox.try_iter().for_each(drop);
        self.act(Action::CloseSession(CloseCommand::Survey(session)));
        let plan = self.inbox.try_iter().find_map(|event| match event {
            Event::CloseSurvey(summary) => Some(summary.plan),
            _ => None,
        });
        let plan = plan.unwrap();
        let choice = CloseCommand::Choose(plan, CloseChoice::Close);
        (plan, self.hear(Action::CloseSession(choice)))
    }

    /// Everything that the window is told of saves until none is left.
    fn told_of_saves(&mut self) -> Vec<(Option<TabId>, String)> {
        let mut told = Vec::new();
        self.until("it does not end", |window| {
            let local = &window.local;
            let is_over =
                local.save_all.is_empty() && local.saves.is_empty() && local.saving.is_none();
            told.extend(window.inbox.try_iter().filter_map(|event| match event {
                Event::Saved(tab, _, text) => Some((Some(tab), text)),
                Event::SavedAll(_, report) => Some((None, labels(&report.left).join(", "))),
                _ => None,
            }));
            is_over
        });
        told
    }
}

/// Quit, Keep Edits for a file that a waiting Save All has not come to: when they
/// can not be stored, or the user takes it back, it is still to be saved.
#[test]
fn a_keep_that_does_not_happen_leaves_the_file_to_save_all() {
    for fails in [true, false] {
        for name in ["a.txt", "b.txt"] {
            let Some(setup) = Setup::new() else { return };
            let faults = Arc::new(FailsAt::default());
            let mut window = setup.window_of(Options {
                faults: Some(faults.clone()),
                ..setup.options()
            });
            let paths = window.wait_with(&setup, &THREE);
            let after = After::QuitTab(window.tab(name));
            window.hear(Action::Guard(After::Quit));
            let asked = window.hear(Action::Guard(after));
            assert_eq!(asked, Heard::Question(Some(3)));
            if fails {
                faults.set(Some(crate::document::IoPoint::Write));
                let heard = window.hear(Action::KeepEdits(after));
                assert!(matches!(heard, Heard::NotKept(_)), "{heard:?}");
                faults.set(None);
            } else {
                window.act(Action::KeepEdits(after));
            }
            window.act(Action::CancelGuard);
            window.come_back(&setup);
            let report = window.report();
            assert_eq!((report.saved, report.left.len()), (3, 0), "{report:?}");
            for (name, path) in THREE.iter().zip(&paths) {
                assert!(!window.has_changes(name), "{name}");
                assert_eq!(fs::read_to_string(path).unwrap(), format!("mine {name}"));
            }
            window.close();
        }
    }
}

/// C10: the Save All of a question leaves edits alone that were kept in an earlier
/// quit and that nobody has loaded, also when it goes on after a drop. That of the
/// command saves them.
#[test]
fn a_question_leaves_kept_edits_alone() {
    for drops in [false, true] {
        let Some(setup) = Setup::new() else { return };
        let (mut window, paths) = setup.kept_beside(&["a.txt", "b.txt"]);
        window.connect_there();
        for name in ["b.txt", "a.txt"] {
            window.show(name);
            window.insert("more ");
        }
        let a = After::QuitTab(window.tab("a.txt"));
        window.hear(Action::Guard(After::Quit));
        assert_eq!(window.hear(Action::Guard(a)), Heard::Question(Some(2)));
        if drops {
            window.cut_at(1);
            window.inbox.try_iter().for_each(drop);
            window.act(Action::SaveAllGuard(a));
            window.until("not cut", |window| window.away().is_some());
            setup.remote.server.go();
            let heard = window.heard();
            assert!(matches!(heard, Heard::Question(_)), "{heard:?}");
            window.act(Action::CancelGuard);
            window.come_back(&setup);
            let report = window.report();
            assert_eq!((report.saved, report.left.len()), (2, 0), "{report:?}");
        } else {
            assert_eq!(window.hear(Action::SaveAllGuard(a)), Heard::GoesOn);
        }
        assert_eq!(fs::read_to_string(&paths[2]).unwrap(), "k.txt");
        window.act(Action::CancelGuard);
        assert_eq!(window.save_all().saved, 1);
        assert_eq!(fs::read_to_string(&paths[2]).unwrap(), "mine k.txt");
        window.close();
    }
}

/// C3: kept edits that can not be read are listed. There is no text to save.
#[test]
fn damaged_kept_edits_are_listed() {
    let Some(setup) = Setup::new() else { return };
    let (window, _) = setup.kept_beside(&["a.txt"]);
    window.close();
    setup.damage_kept_edits();
    let mut window = setup.window();
    window.connect_there();
    window.show("a.txt");
    let report = window.save_all();
    let left = labels(&report.left);
    assert_eq!(left.len(), 1, "{report:?}");
    assert_eq!(left, ["k.txt: its kept edits could not be read"]);
    assert_eq!(report.saved, 0);
    window.close();
}

/// The save of a Save All was cut as it replaced the file. The user gives the text
/// up, or has it kept, and then stays. When the server is back the file has another
/// text, and the user hears of that.
#[test]
fn a_cut_save_is_told_of_after_its_question() {
    for keeps in [true, false] {
        let Some(setup) = Setup::new() else { return };
        let mut window = setup.window();
        let paths = setup.edited(&mut window, &["b.txt", "a.txt"]);
        window.cut_at(1);
        window.act(Action::SaveAll);
        window.until("not cut", |window| window.away().is_some());
        setup.remote.server.go();
        window.until("does not wait", |window| window.waits_for().is_some());
        let a = window.tab("a.txt");
        if keeps {
            let after = After::QuitTab(a);
            window.hear(Action::Guard(After::Quit));
            let asked = window.hear(Action::Guard(after));
            assert_eq!(asked, Heard::Question(Some(2)));
            assert_eq!(window.hear(Action::KeepEdits(after)), Heard::GoesOn);
        } else {
            let after = After::Close(a);
            let asked = window.hear(Action::Guard(after));
            assert_eq!(asked, Heard::Question(None));
            window.inbox.try_iter().for_each(drop);
            window.act(Action::Discard(after, None));
            let mut events = window.inbox.try_iter();
            assert!(events.any(|event| matches!(event, Event::Uncertain(..))));
        }
        window.act(Action::CancelGuard);
        fs::write(&paths[1], "theirs, and longer").unwrap();
        window.inbox.try_iter().for_each(drop);
        window.come_back(&setup);
        let told = window.told_of_saves();
        let hears = |(tab, text): &(Option<TabId>, String)| {
            *tab == Some(a) || tab.is_none() && text.contains("a.txt: changed on web1")
        };
        assert!(told.iter().any(hears), "{keeps} {told:?}");
        assert!(window.has_changes("a.txt") && !window.has_changes("b.txt"));
        assert_eq!(fs::read_to_string(&paths[1]).unwrap(), "theirs, and longer");
        window.close();
    }
}

/// Close Tab, Discard, and then Cancel at the question about kept edits that this
/// window does not have: the text stays, so it is still to be saved.
#[test]
fn a_discard_that_ends_at_kept_edits_leaves_the_file_to_save_all() {
    let Some(setup) = Setup::new() else { return };
    let (window, _) = setup.kept_beside(&["a.txt"]);
    window.close();
    setup.damage_kept_edits();
    let mut window = setup.window();
    window.connect_there();
    for name in ["k.txt", "a.txt"] {
        window.show(name);
        window.insert("new ");
    }
    window.lose(&setup);
    window.act(Action::SaveAll);
    window.until("does not wait", |window| window.waits_for().is_some());
    let after = After::Close(window.tab("k.txt"));
    assert_eq!(window.hear(Action::Guard(after)), Heard::Question(None));
    window.inbox.try_iter().for_each(drop);
    window.act(Action::Discard(after, None));
    let asks = window
        .inbox
        .try_iter()
        .any(|event| matches!(event, Event::KeptGuard(..)));
    assert!(asks);
    window.act(Action::CancelGuard);
    window.come_back(&setup);
    let report = window.report();
    assert_eq!((report.saved, report.left.len()), (2, 0), "{report:?}");
    assert!(!window.has_changes("k.txt"));
    window.close();
}

/// Quit, Discard for a file that a waiting Save All was to save, and Cancel at the
/// next question. The tab says that it is not saved.
#[test]
fn a_discarded_file_says_that_it_is_not_saved() {
    // Its save is in the queue, or will be at once, or is that of a later turn.
    for (name, is_queued) in [("a.txt", true), ("a.txt", false), ("b.txt", true)] {
        let Some(setup) = Setup::new() else { return };
        let mut window = setup.window();
        if is_queued {
            window.wait_with(&setup, &THREE);
        } else {
            window.begin_to_wait(&setup, &THREE);
        }
        let after = After::QuitTab(window.tab(name));
        window.hear(Action::Guard(After::Quit));
        window.hear(Action::Guard(after));
        assert_eq!(window.hear(Action::Discard(after, None)), Heard::GoesOn);
        window.act(Action::CancelGuard);
        let state = window.local.state(window.tab(name)).unwrap();
        let message = state.screen.message.clone();
        assert_eq!(message, format!("Save of {name} was given up"));
        window.come_back(&setup);
        let report = window.report();
        assert_eq!((report.saved, report.left.len()), (2, 0), "{report:?}");
        assert!(window.has_changes(name));
        window.close();
    }
}

/// The session is closed while its Save All waits, and each file is discarded. The
/// close goes on also in the moment when the turn passes on from one file to the
/// next.
#[test]
fn a_close_goes_on_between_two_turns() {
    for polls in 0..4 {
        let Some(setup) = Setup::new() else { return };
        let mut window = setup.window();
        window.wait_with(&setup, &THREE);
        let (plan, mut heard) = window.begin_close();
        for name in THREE {
            assert!(
                matches!(heard, Heard::Question(_)),
                "{name} {polls} {heard:?}"
            );
            let after = After::CloseSession(window.tab(name));
            window.act(Action::Discard(after, None));
            for _ in 0..polls {
                window.local.poll_background();
            }
            if name != THREE[2] {
                heard = window.hear(Action::CloseSession(CloseCommand::Step(plan)));
            }
        }
        window.close();
    }
}

/// The last turn is over, and a file was left in an earlier one. The quit or the
/// close asks about it, and does not end with the list of the Save All.
#[test]
fn a_file_that_was_left_is_asked_about() {
    for (quits, polls) in [(true, 0), (true, 1), (false, 0), (false, 1), (false, 2)] {
        let Some(setup) = Setup::new() else { return };
        let mut window = setup.window();
        let paths = setup.edited(&mut window, &["a.txt", "b.txt"]);
        fs::write(&paths[1], "theirs, and longer").unwrap();
        window.act(Action::Switch(window.tab("b.txt")));
        window.save_all_until_cut(&setup, 1);
        let [a, b] = ["a.txt", "b.txt"].map(|name| window.tab(name));
        let uncertain = window.local.state(a).unwrap().uncertain;
        let heard = if quits {
            window.hear(Action::Guard(After::Quit));
            window.hear(Action::Guard(After::QuitTab(a)));
            window.act(Action::Discard(After::QuitTab(a), uncertain));
            for _ in 0..polls {
                window.local.poll_background();
            }
            window.hear(Action::Guard(After::QuitTab(b)))
        } else {
            let (plan, _) = window.begin_close();
            window.act(Action::Discard(After::CloseSession(a), uncertain));
            for _ in 0..polls {
                window.local.poll_background();
            }
            window.hear(Action::CloseSession(CloseCommand::Step(plan)))
        };
        assert!(
            matches!(heard, Heard::Question(_)),
            "{quits} {polls} {heard:?}"
        );
        window.close();
    }
}

/// No file can be saved, so the questions of the quit begin on Keep Edits. The one
/// whether a cut save has arrived begins on Cancel, and those after it do.
#[test]
fn questions_begin_as_the_one_about_a_cut_save() {
    let Some(setup) = Setup::new() else { return };
    let mut window = setup.window();
    setup.edited(&mut window, &["b.txt", "a.txt"]);
    window.save_all_until_cut(&setup, 1);
    let [a, b] = ["a.txt", "b.txt"].map(|name| After::QuitTab(window.tab(name)));
    let from_cancel = |window: &mut Window, action| {
        window.inbox.try_iter().for_each(drop);
        window.act(action);
        let mut events = window.inbox.try_iter();
        events.find_map(|event| match event {
            Event::Unsaved(_, _, unsaved) => Some(unsaved.buttons.from_cancel),
            Event::Uncertain(..) => Some(true),
            _ => None,
        })
    };
    window.hear(Action::Guard(After::Quit));
    assert_eq!(from_cancel(&mut window, Action::Guard(a)), Some(false));
    let discard = Action::Discard(a, None);
    assert_eq!(from_cancel(&mut window, discard), Some(true));
    let discard = Action::Discard(
        a,
        window.local.state(window.tab("a.txt")).unwrap().uncertain,
    );
    window.hear(discard);
    assert_eq!(from_cancel(&mut window, Action::Guard(b)), Some(true));
    window.close();
}

/// Edits that are kept in a quit are not saved by the Save All that waits, also when
/// the user stays. While they are being stored, it still waits.
#[test]
fn a_kept_file_is_left_out_of_save_all() {
    for name in ["a.txt", "b.txt"] {
        let Some(setup) = Setup::new() else { return };
        let mut window = setup.window();
        let paths = window.wait_with(&setup, &THREE);
        let after = After::QuitTab(window.tab(name));
        window.hear(Action::Guard(After::Quit));
        window.hear(Action::Guard(after));
        window.inbox.try_iter().for_each(drop);
        window.act(Action::KeepEdits(after));
        assert!(window.local.keeping.is_some());
        for _ in 0..3 {
            window.local.poll_save_all().unwrap();
            let progress = window.local.save_all_progress().unwrap();
            assert!(progress.waits_for.is_some());
            assert_eq!((progress.saved, progress.total), (0, 3));
            assert_eq!(labels(&window.local.save_all[0].left), [""; 0]);
        }
        assert_eq!(window.heard(), Heard::GoesOn);
        window.act(Action::CancelGuard);
        window.come_back(&setup);
        let report = window.report();
        assert_eq!((report.saved, report.left.len()), (2, 0), "{report:?}");
        assert!(window.has_changes(name));
        let at = THREE.iter().position(|other| *other == name).unwrap();
        assert_eq!(fs::read_to_string(&paths[at]).unwrap(), name);
        window.close();
    }
}

/// Save All is chosen again after a file was saved. What came of its last turn
/// counts.
#[test]
fn a_file_counts_as_in_its_last_turn() {
    let Some(setup) = Setup::new() else { return };
    let mut window = setup.window();
    let paths = setup.edited(&mut window, &["a.txt", "b.txt"]);
    window.act(Action::Switch(window.tab("a.txt")));
    window.save_all_until_cut(&setup, 2);
    assert_eq!(window.local.save_all_progress().unwrap().saved, 1);
    window.insert("more ");
    fs::write(&paths[0], "theirs, and longer").unwrap();
    window.act(Action::SaveAll);
    window.come_back(&setup);
    let report = window.report();
    assert_eq!(report.saved, 1);
    assert_eq!(labels(&report.left), ["a.txt: changed on web1"]);
    window.close();
}

/// The same for kept edits that can not be read. They are listed as long as nothing
/// was typed in their place.
#[test]
fn damaged_kept_edits_are_listed_until_something_is_saved() {
    for is_typed in [false, true] {
        let Some(setup) = Setup::new() else { return };
        let (window, paths) = setup.kept_beside(&["a.txt"]);
        window.close();
        setup.damage_kept_edits();
        let mut window = setup.window();
        window.connect_there();
        window.show("a.txt");
        window.act(Action::SaveAll);
        window.until("k.txt had no turn", |window| {
            !window.local.save_all[0].left.is_empty()
        });
        // Another file is changed meanwhile, so the run goes on.
        window.insert("new ");
        window.lose(&setup);
        window.until("does not wait", |window| window.waits_for().is_some());
        if is_typed {
            window.show("k.txt");
            window.insert("new ");
        }
        window.act(Action::SaveAll);
        window.come_back(&setup);
        let report = window.report();
        let text = fs::read_to_string(&paths[1]).unwrap();
        if is_typed {
            assert_eq!((report.saved, labels(&report.left).len()), (2, 0));
            assert_eq!(text, "new k.txt");
        } else {
            assert_eq!(report.saved, 1);
            let listed = ["k.txt: its kept edits could not be read"];
            assert_eq!(labels(&report.left), listed);
            assert_eq!(text, "k.txt");
        }
        window.close();
    }
}

/// The user closes the session while its Save All waits, and takes that back as it
/// goes on again. They still read what came of it.
#[test]
fn a_canceled_close_leaves_the_report() {
    let Some(setup) = Setup::new() else { return };
    let mut window = setup.window();
    window.wait_with(&setup, &THREE);
    window.inbox.try_iter().for_each(drop);
    let session = window.session();
    window.act(Action::CloseSession(CloseCommand::Survey(session)));
    let plan = window.inbox.try_iter().find_map(|event| match event {
        Event::CloseSurvey(summary) => Some(summary.plan),
        _ => None,
    });
    let plan = plan.unwrap();
    // Nothing polls the coordinator while the login goes on.
    setup.remote.server.come_back();
    window.until("not back", |window| {
        match window.connections.away(&web1()) {
            None => true,
            Some(Away::Reconnecting {
                next: Some(next), ..
            }) => {
                window.connections.pass(next);
                false
            }
            _ => false,
        }
    });
    let choice = CloseCommand::Choose(plan, CloseChoice::Close);
    window.act(Action::CloseSession(choice));
    window.act(Action::CloseSession(CloseCommand::Cancel(plan)));
    let report = window.report();
    assert_eq!((report.saved, report.left.len()), (3, 0), "{report:?}");
    window.close();
}
