//! A save that was cut off and that the user gave up, and what comes after it. Nobody knows
//! whether the server has its text, until the next save looks for it.

use super::{
    entries::{Gate, rename},
    save_all::Heard,
    *,
};
use std::cell::Cell;

/// What `notes.txt` has at first.
const BEFORE: &str = "one\n";
/// The text of the save that was given up.
const CUT: &str = "mine one\n";
/// The text of the next one.
const NEXT: &str = "mine more one\n";
const THEIRS: &str = "theirs, and longer\n";

/// How saves ended, with what the window said about them.
type Ended = Vec<(SaveResult, String)>;

impl Window {
    fn ended(&self) -> Ended {
        let ended = self.inbox.try_iter().filter_map(|event| match event {
            Event::Saved(_, result, text) => Some((result, text)),
            _ => None,
        });
        ended.collect()
    }

    /// Do this, and wait until no save runs or waits.
    #[track_caller]
    fn ends(&mut self, action: Action) -> Ended {
        self.ended();
        self.act(action);
        self.saved();
        self.ended()
    }

    /// The file has the text of the tab now, and the window said so and nothing else.
    #[track_caller]
    fn has_saved(&mut self, ended: Ended, path: &Path, what: &str) {
        let name = path.file_name().unwrap().display();
        let said = format!("Saved {name} to web1");
        assert_eq!(ended, [(SaveResult::Saved, said)], "{what}");
        assert_eq!(fs::read_to_string(path).unwrap(), self.text(), "{what}");
        assert!(!self.local.tab.screen.modified, "{what}");
    }

    #[track_caller]
    fn saves(&mut self, path: &Path, what: &str) {
        let ended = self.ends(Action::Save(None));
        self.has_saved(ended, path, what);
    }
}

/// The save of `notes.txt` is cut off at this step and given up. Then the server is back. It
/// has the text of that save after [`Step::Confirm`], and not after [`Step::Swap`].
#[track_caller]
fn give_up_at(window: &mut Window, setup: &Setup, at: Step) {
    cut_off_at(window, setup, at, Action::Save(None));
    give_up(window, "notes.txt", || {});
    window.come_back(setup);
    window.saved();
}

/// `notes.txt` with the text [`CUT`], whose save was given up.
#[track_caller]
fn given_up(setup: &Setup, at: Step) -> (PathBuf, Window) {
    let notes = setup.remote.write("notes.txt", BEFORE.as_bytes());
    let mut window = setup.window();
    window.open(&[&notes]);
    window.insert("mine ");
    give_up_at(&mut window, setup, at);
    let there = if at == Step::Swap { BEFORE } else { CUT };
    assert_eq!(fs::read_to_string(&notes).unwrap(), there);
    (notes, window)
}

/// The user gives up a save that was cut off at one of its steps, while it waits for the
/// server or while it runs, and then stays. Nobody else has changed the file, whatever
/// became of that save.
#[test]
fn a_save_that_is_given_up_is_no_change_by_others() {
    for (at, runs) in [
        (Step::Swap, false),
        (Step::Confirm, false),
        (Step::Confirm, true),
    ] {
        for typed in [false, true] {
            let what = format!("{at:?}, runs: {runs}, typed: {typed}");
            let Some(setup) = Setup::new() else { return };
            let notes = setup.remote.write("notes.txt", BEFORE.as_bytes());
            let mut window = setup.window();
            window.open(&[&notes]);
            window.insert("mine ");
            let is_discarded = Arc::new(AtomicBool::new(!runs));
            if runs {
                let files = window.files();
                let (cut, goes_on) = (files.clone(), is_discarded.clone());
                files.at_each_step(move |step| {
                    if step == at {
                        while !goes_on.load(Ordering::Acquire) {
                            thread::sleep(Duration::from_millis(1));
                        }
                        cut.cut();
                    }
                    Ok(())
                });
                window.ask_to_save();
                window.until("not there", |_| fs::read_to_string(&notes).unwrap() == CUT);
            } else {
                cut_off_at(&mut window, &setup, at, Action::Save(None));
            }
            give_up(&mut window, "notes.txt", || {
                is_discarded.store(true, Ordering::Release);
            });
            window.until("not away", |window| window.away().is_some());
            setup.remote.server.go();
            window.come_back(&setup);
            window.saved();
            let there = if at == Step::Swap { BEFORE } else { CUT };
            assert_eq!(fs::read_to_string(&notes).unwrap(), there, "{what}");
            if typed {
                window.insert("more ");
            }
            window.saves(&notes, &what);
            assert_eq!(window.text(), if typed { NEXT } else { CUT }, "{what}");
            window.close();
            assert!(setup.is_clean(), "{what}");
        }
    }
}

/// The next save arrives without the edit, twice while the server is away, and at a close,
/// which waits for it.
#[test]
fn what_is_saved_after_a_save_that_was_given_up_arrives() {
    for at in [Step::Swap, Step::Confirm] {
        let what = format!("{at:?}");
        let Some(setup) = Setup::new() else { return };
        let (notes, mut window) = given_up(&setup, at);
        window.act(Action::Command(Command::Undo));
        assert_eq!(window.text(), BEFORE);
        window.saves(&notes, &what);

        window.insert("a ");
        give_up_at(&mut window, &setup, at);
        window.lose(&setup);
        window.ended();
        for text in ["b ", "c "] {
            window.insert(text);
            window.ask_to_save();
        }
        window.come_back(&setup);
        window.saved();
        window.has_saved(window.ended(), &notes, &what);

        window.insert("d ");
        give_up_at(&mut window, &setup, at);
        window.insert("e ");
        let text = window.text();
        let after = After::Close(window.tab("notes.txt"));
        window.act(Action::Guard(after));
        assert!(matches!(window.heard(), Heard::Question(_)), "{what}");
        assert_eq!(
            window.hear(Action::SaveGuard(after, None)),
            Heard::GoesOn,
            "{what}"
        );
        assert_eq!(fs::read_to_string(&notes).unwrap(), text, "{what}");
        window.close();
    }
}

/// A change by somebody else stays one, and it stays on the server. A file that was moved
/// away and comes back is the one it was.
#[test]
fn a_change_after_a_save_that_was_given_up_is_seen() {
    for at in [Step::Swap, Step::Confirm] {
        for is_away in [false, true] {
            let what = format!("{at:?}, moved away: {is_away}");
            let Some(setup) = Setup::new() else { return };
            let (notes, mut window) = given_up(&setup, at);
            window.insert("more ");
            let away = setup.remote.path("away.txt");
            if is_away {
                fs::rename(&notes, &away).unwrap();
            } else {
                fs::write(&notes, THEIRS).unwrap();
            }
            for _ in 0..2 {
                let ended = window.ends(Action::Save(None));
                let is_asked = matches!(ended[..], [(SaveResult::Conflict(_), _)]);
                assert!(is_asked, "{what}: {ended:?}");
            }
            if is_away {
                assert!(!notes.exists(), "{what}");
                fs::rename(&away, &notes).unwrap();
                window.saves(&notes, &what);
            } else {
                assert_eq!(fs::read_to_string(&notes).unwrap(), THEIRS, "{what}");
            }
            assert_eq!(window.text(), NEXT, "{what}");
            window.close();
        }
    }
}

/// Once the next save has arrived, nobody looks for the text any more. Then it is a change by
/// somebody else, even if they have written the same.
#[test]
fn a_text_that_was_given_up_is_known_until_the_next_save() {
    let Some(setup) = Setup::new() else { return };
    let (notes, mut window) = given_up(&setup, Step::Swap);
    window.insert("more ");
    window.saves(&notes, "");
    fs::write(&notes, CUT).unwrap();
    window.insert("again ");
    let ended = window.ends(Action::Save(None));
    let is_asked = matches!(ended[..], [(SaveResult::Conflict(_), _)]);
    assert!(is_asked, "{ended:?}");
    assert_eq!(fs::read_to_string(&notes).unwrap(), CUT);
    window.close();
}

/// The user stores their text as a copy and has the file of the others in the tab. That is
/// another document, which has nothing to look for.
#[test]
fn a_document_that_took_the_place_has_no_text_to_look_for() {
    let Some(setup) = Setup::new() else { return };
    let (notes, mut window) = given_up(&setup, Step::Confirm);
    fs::write(&notes, THEIRS).unwrap();
    let ended = window.ends(Action::Save(None));
    let conflict = match &ended[..] {
        [(SaveResult::Conflict(conflict), _)] => *conflict,
        _ => panic!("not asked: {ended:?}"),
    };
    let copy = setup.remote.path("copy.txt");
    window.act(Action::SaveConflictCopy(conflict, copy.clone()));
    let before = conflict.document;
    window.until("not opened", |window| {
        window
            .local
            .tab
            .screen
            .document
            .is_some_and(|now| now != before)
    });
    window.settled();
    assert_eq!(window.text(), THEIRS);
    assert_eq!(fs::read_to_string(&copy).unwrap(), CUT);
    window.insert("more ");
    window.saves(&notes, "");
    window.close();
}

/// The next save can be cut off as well, while it looks and at its own steps, and given up.
#[test]
fn the_save_after_one_that_was_given_up_can_be_cut_off() {
    for step in [
        Step::Arrived,
        Step::LookAgain,
        Step::Same,
        Step::Swap,
        Step::Confirm,
    ] {
        for is_given_up in [false, true] {
            let what = format!("{step:?}, given up: {is_given_up}");
            let Some(setup) = Setup::new() else { return };
            let (notes, mut window) = given_up(&setup, Step::Confirm);
            window.insert("more ");
            window.ended();
            cut_off_at(&mut window, &setup, step, Action::Save(None));
            assert_eq!(window.ended(), [], "{what}");
            if is_given_up {
                give_up(&mut window, "notes.txt", || {});
            }
            window.come_back(&setup);
            window.saved();
            if is_given_up {
                window.insert("again ");
                window.saves(&notes, &what);
                assert_eq!(window.text(), "mine more again one\n", "{what}");
            } else {
                window.has_saved(window.ended(), &notes, &what);
                assert_eq!(window.text(), NEXT, "{what}");
            }
            window.close();
        }
    }
}

/// The text that was given up is only looked for. It is not sent any more.
#[test]
fn a_text_that_was_given_up_is_not_sent() {
    let Some(setup) = Setup::new() else { return };
    let (notes, mut window) = given_up(&setup, Step::Swap);
    window.insert("more ");
    let steps = Arc::new(Mutex::new(Vec::new()));
    let seen = steps.clone();
    window.files().at_each_step(move |step| {
        if matches!(step, Step::Arrived | Step::Create | Step::Swap) {
            seen.lock().unwrap().push(step);
        }
        Ok(())
    });
    window.saves(&notes, "");
    let steps = steps.lock().unwrap();
    assert_eq!(*steps, [Step::Arrived, Step::Create, Step::Swap]);
    window.close();
}

/// The text is known only as long as its document is open. So the tab stays awake until the
/// next save has looked for it.
#[test]
fn a_tab_whose_save_was_given_up_stays_awake() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", BEFORE.as_bytes());
    let other = setup.remote.write("other.txt", b"other\n");
    let mut window = setup.window();
    window.open(&[&other]);
    window.open(&[&notes]);
    window.insert("mine ");
    let [tab, other] = ["notes.txt", "other.txt"].map(|name| window.tab(name));
    cut_off_at(&mut window, &setup, Step::Confirm, Action::Save(None));
    // After this answer nothing else keeps it awake.
    give_up_in(&mut window, After::CloseSession(tab), || {});
    window.come_back(&setup);
    window.saved();
    window.act(Action::Switch(other));
    window.settled();
    for _ in 0..200 {
        window.local.poll_background();
        assert_eq!(window.local.put_to_sleep(&[tab]), 0);
        thread::sleep(Duration::from_millis(1));
    }
    window.act(Action::Switch(tab));
    window.insert("more ");
    window.saves(&notes, "");
    window.act(Action::Switch(other));
    window.until("it stays awake", |window| {
        window.local.put_to_sleep(&[tab]) == 1
    });
    window.close();
}

/// Nothing of a save that was given up runs or waits. So Close Session asks about its tab, as
/// about any other with unsaved changes, and goes on after each answer.
#[test]
fn a_session_with_a_save_that_was_given_up_can_be_closed() {
    for (at, is_away, is_undone, saves) in [
        (Step::Swap, false, false, true),
        (Step::Confirm, false, false, true),
        (Step::Confirm, false, true, true),
        (Step::Confirm, false, true, false),
        (Step::Confirm, true, false, false),
    ] {
        let what = format!("{at:?}, away: {is_away}, undone: {is_undone}, saves: {saves}");
        let Some(setup) = Setup::new() else { return };
        let (notes, mut window) = given_up(&setup, at);
        if is_undone {
            window.act(Action::Command(Command::Undo));
            assert_eq!(window.text(), BEFORE, "{what}");
        }
        if is_away {
            window.lose(&setup);
        }
        let text = window.text();
        let survey = window.survey(window.session());
        assert_eq!(survey.blockers, [""; 0], "{what}");
        assert_eq!(survey.files, 1, "{what}");
        let choice = CloseCommand::Choose(survey.plan, CloseChoice::Close);
        let asked = window.hear(Action::CloseSession(choice));
        assert!(matches!(asked, Heard::Question(_)), "{what}: {asked:?}");
        let tab = window.tab("notes.txt");
        let after = After::CloseSession(tab);
        let uncertain = window.local.state(tab).unwrap().uncertain;
        let answer = if saves {
            Action::SaveGuard(after, None)
        } else {
            Action::Discard(after, uncertain)
        };
        assert_eq!(window.hear(answer), Heard::GoesOn, "{what}");
        window.act(Action::CloseSession(CloseCommand::Step(survey.plan)));
        window.has_closed();
        // What was discarded is not written.
        let there = if saves { text.as_str() } else { CUT };
        assert_eq!(fs::read_to_string(&notes).unwrap(), there, "{what}");
        window.close();
    }
}

/// The next save waits for the server, and the user keeps the edits instead, or gives them
/// another name. Nothing has failed, and nothing says so.
#[test]
fn nothing_is_said_about_a_save_that_was_given_up() {
    for is_new in [false, true] {
        let what = format!("Save As: {is_new}");
        let Some(setup) = Setup::new() else { return };
        let (notes, mut window) = given_up(&setup, Step::Confirm);
        window.insert("more ");
        window.lose(&setup);
        window.ask_to_save();
        window.ended();
        let copy = setup.remote.path("copy.txt");
        if is_new {
            window.act(Action::Save(Some(copy.clone())));
        } else {
            assert_eq!(window.keep_of(window.tab("notes.txt")), Ok(()));
            window.act(Action::CancelGuard);
        }
        window.come_back(&setup);
        window.saved();
        if is_new {
            window.has_saved(window.ended(), &copy, &what);
            assert_eq!(fs::read_to_string(&notes).unwrap(), CUT);
        } else {
            assert_eq!(window.ended(), [], "{what}");
            window.saves(&notes, &what);
        }
        assert_eq!(window.text(), NEXT, "{what}");
        window.close();
    }
}

/// The server stops answering at each look. That ends the save like any other, and the next
/// one looks again.
#[test]
fn a_look_without_an_answer_has_an_end() {
    let Some(setup) = Setup::new() else { return };
    let (notes, mut window) = given_up(&setup, Step::Confirm);
    window.insert("more ");
    window.ended();
    let ends = Ends::of(&window);
    ends.at(Step::Arrived, End::Server);
    window.ask_to_save();
    window.is_cut();
    assert_eq!(window.ended(), []);
    ends.at(Step::Arrived, End::Server);
    window.is_cut();
    let failed = (SaveResult::Failed, super::GIVEN_UP.to_owned());
    assert_eq!(window.ended(), [failed]);
    ends.nowhere();
    window.until("not back", |window| window.away().is_none());
    assert!(window.local.saves.is_empty());
    window.saves(&notes, "");
    assert_eq!(window.text(), NEXT);
    window.close();
}

/// A save that can not begin has found nothing out, and a Save As that fails is about another
/// file.
#[test]
fn a_save_that_fails_before_it_looks_forgets_nothing() {
    for is_given_up in [false, true] {
        let what = format!("given up: {is_given_up}");
        let Some(setup) = Setup::new() else { return };
        let notes = setup.remote.write("notes.txt", BEFORE.as_bytes());
        let mut window = setup.window();
        window.open(&[&notes]);
        window.insert("mine ");
        cut_off_at(&mut window, &setup, Step::Confirm, Action::Save(None));
        if is_given_up {
            give_up(&mut window, "notes.txt", || {});
            window.come_back(&setup);
            window.saved();
            window.insert("more ");
            let copy = setup.remote.path("missing").join("copy.txt");
            let ended = window.ends(Action::Save(Some(copy)));
            assert!(matches!(ended[..], [(SaveResult::Failed, _)]), "{ended:?}");
        }
        window.ended();
        // A window writes this file before each save.
        let mut instances = fs::read_dir(setup.options().root.join("instances")).unwrap();
        let state = instances.next().unwrap().unwrap().path().join("state");
        let aside = state.with_file_name("aside");
        fs::rename(&state, &aside).unwrap();
        fs::create_dir(&state).unwrap();
        if is_given_up {
            window.act(Action::Save(None));
        } else {
            window.come_back(&setup);
        }
        window.saved();
        let ended = window.ended();
        let is_refused = matches!(ended[..], [(SaveResult::Failed, _)]);
        assert!(is_refused, "{what}: {ended:?}");
        fs::remove_dir(&state).unwrap();
        fs::rename(&aside, &state).unwrap();
        window.saves(&notes, &what);
        window.close();
    }
}

/// The file has another name when the next save looks for the text.
#[test]
fn a_save_that_was_given_up_is_known_under_another_name() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let notes = site.join("notes.txt");
    window.open(&[&notes]);
    window.insert("mine ");
    cut_off_at(&mut window, &setup, Step::Confirm, Action::Save(None));
    let tab = window.tab("notes.txt");
    give_up_in(&mut window, After::CloseSession(tab), || {});
    window.come_back(&setup);
    window.saved();
    window.told();
    window.entry(rename(&notes, "renamed.txt")).unwrap();
    window.insert("more ");
    window.saves(&site.join("renamed.txt"), "");
    assert_eq!(window.text(), NEXT);
    assert!(!notes.exists());
    window.close();
}

/// The user gives the next save up, too, while it looks. The one after that looks again.
#[test]
fn a_save_that_is_given_up_while_it_looks_forgets_nothing() {
    for step in [Step::Arrived, Step::LookAgain] {
        let what = format!("{step:?}");
        let Some(setup) = Setup::new() else { return };
        let (notes, mut window) = given_up(&setup, Step::Confirm);
        window.insert("more ");
        let gate = Gate::at(&window, step);
        window.ask_to_save();
        gate.reached(&mut window);
        let gate = Cell::new(Some(gate));
        give_up(&mut window, "notes.txt", || drop(gate.take()));
        window.files().at_each_step(|_| Ok(()));
        window.saved();
        assert_eq!(fs::read_to_string(&notes).unwrap(), CUT, "{what}");
        window.saves(&notes, &what);
        assert_eq!(window.text(), NEXT, "{what}");
        window.close();
    }
}

/// The look has found the text, and the user gives the next save up before the window has
/// heard of that. Then nothing of it is written.
#[test]
fn a_save_that_is_given_up_right_after_the_look_is_not_written() {
    let Some(setup) = Setup::new() else { return };
    let (notes, mut window) = given_up(&setup, Step::Confirm);
    window.insert("more ");
    let gate = Gate::at(&window, Step::Arrived);
    window.ask_to_save();
    gate.reached(&mut window);
    drop(gate);
    // The look ends, and nobody asks for it.
    thread::sleep(Duration::from_millis(100));
    give_up(&mut window, "notes.txt", || {});
    window.saved();
    assert_eq!(fs::read_to_string(&notes).unwrap(), CUT);
    window.saves(&notes, "");
    assert_eq!(window.text(), NEXT);
    window.close();
}

/// ede is killed before the next save.
#[test]
fn a_save_that_was_given_up_is_known_after_a_crash() {
    let Some(setup) = Setup::new() else { return };
    let (notes, mut window) = given_up(&setup, Step::Confirm);
    window.insert("more ");
    window.back_up();
    window.kill();
    let mut window = setup.next_window();
    window.connect();
    assert_eq!(window.text(), NEXT);
    window.saves(&notes, "");
    window.close();
}

/// Nobody looks for the text of an Overwrite that was given up. The next save asks about it
/// like about any other change, so that nothing is lost.
#[test]
fn an_overwrite_that_was_given_up_is_asked_about_again() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", BEFORE.as_bytes());
    let mut window = setup.window();
    window.open(&[&notes]);
    window.insert("mine ");
    window.lose(&setup);
    assert_eq!(window.keep_of(window.tab("notes.txt")), Ok(()));
    window.close();
    setup.remote.server.come_back();
    fs::write(&notes, THEIRS).unwrap();
    let mut window = setup.next_window();
    window.connect();
    let asks = |window: &mut Window| {
        let ended = window.ends(Action::Save(None));
        match &ended[..] {
            [(SaveResult::ChangedMeanwhile(conflict, _), _)] => *conflict,
            _ => panic!("not asked: {ended:?}"),
        }
    };
    let overwrite = Action::Overwrite(asks(&mut window));
    cut_off_at(&mut window, &setup, Step::Confirm, overwrite);
    assert_eq!(fs::read_to_string(&notes).unwrap(), CUT);
    give_up(&mut window, "notes.txt", || {});
    window.come_back(&setup);
    window.saved();
    let survey = window.survey(window.session());
    assert_eq!((&survey.blockers[..], survey.files), (&[][..], 1));
    window.insert("more ");
    let overwrite = Action::Overwrite(asks(&mut window));
    assert_eq!(fs::read_to_string(&notes).unwrap(), CUT);
    let ended = window.ends(overwrite);
    assert!(matches!(ended[..], [(SaveResult::Saved, _)]), "{ended:?}");
    assert_eq!(fs::read_to_string(&notes).unwrap(), "more mine one\n");
    window.close();
}
