//! Saves beside the copy of a conflict. The copy is another file than that of the tab.

use super::{entries::rename, save_all::Heard, *};
use crate::editor::save_all::SaveAllReport;
use std::time::SystemTime;

/// What holds up the copy while the user goes on.
#[derive(Clone, Copy, Debug, PartialEq)]
enum HeldUp {
    /// The server is away.
    Away,
    /// Another save to this server runs.
    Behind,
    /// Nothing: it is being written.
    Runs,
}

const EACH: [HeldUp; 3] = [HeldUp::Away, HeldUp::Behind, HeldUp::Runs];

/// A tab whose file somebody else has changed, and the user's choice to save a copy.
struct Copied<'a> {
    setup: &'a Setup,
    window: Window,
    notes: PathBuf,
    copy: PathBuf,
    /// When the file had its text that the tab was opened with.
    time: SystemTime,
    held_up: HeldUp,
}

impl<'a> Copied<'a> {
    /// Edit, meet the text of somebody else, and choose Save Copy.
    #[track_caller]
    fn new(setup: &'a Setup, held_up: HeldUp) -> Self {
        let notes = setup.remote.write("notes.txt", b"one\n");
        let big = setup.remote.write("big.txt", b"big\n");
        let copy = setup.remote.path("copy.txt");
        let _ = fs::remove_file(&copy);
        let time = fs::metadata(&notes).unwrap().modified().unwrap();
        let mut window = setup.window();
        window.open(&[&big, &notes]);
        window.insert("mine ");
        fs::write(&notes, "theirs\n").unwrap();
        window.results();
        window.act(Action::Save(None));
        window.saved();
        let results = window.results();
        let [(tab, SaveResult::Conflict(conflict))] = results[..] else {
            panic!("{results:?}");
        };
        match held_up {
            HeldUp::Away => window.lose(setup),
            HeldUp::Behind => {
                window.act(Action::Switch(window.tab("big.txt")));
                window.insert("x ");
                window.act(Action::Save(None));
                window.act(Action::Switch(tab));
            }
            HeldUp::Runs => {}
        }
        // Nothing of a save that runs is heard before the next poll.
        window.act(Action::SaveConflictCopy(conflict, copy.clone()));
        let waiting = usize::from(held_up != HeldUp::Runs);
        assert_eq!(window.local.saves.len(), waiting, "{held_up:?}");
        Self {
            setup,
            window,
            notes,
            copy,
            time,
            held_up,
        }
    }

    /// The file is again as the tab has opened it.
    fn put_back(&self) {
        fs::write(&self.notes, "one\n").unwrap();
        let file = fs::File::options().append(true).open(&self.notes).unwrap();
        file.set_modified(self.time).unwrap();
    }

    /// The text of the file.
    fn file(&self) -> String {
        fs::read_to_string(&self.notes).unwrap()
    }

    #[track_caller]
    fn goes_on(&mut self) {
        if self.held_up == HeldUp::Away {
            self.window.come_back(self.setup);
        }
    }

    /// Wait until all is saved, and until the tab has the text of the others if it gets
    /// that. Returns what was said about this tab, one after the other.
    #[track_caller]
    fn ends(&mut self) -> Vec<SaveResult> {
        self.goes_on();
        self.window.saved();
        self.window.settled();
        let notes = self.window.local.tabs.iter();
        let notes = notes
            .filter(|tab| &*tab.label == "notes.txt")
            .map(|tab| tab.id);
        let notes: Vec<_> = notes.collect();
        let results = self.window.results().into_iter();
        results
            .filter(|(tab, _)| notes.contains(tab))
            .map(|(_, result)| result)
            .collect()
    }
}

/// What was typed since is not in the copy. The next Save is for the file of the tab.
#[test]
fn a_save_behind_a_copy_has_its_turn() {
    let Some(setup) = Setup::new() else { return };
    for held_up in EACH {
        for is_put_back in [false, true] {
            let mut copied = Copied::new(&setup, held_up);
            copied.window.insert("more ");
            if is_put_back {
                copied.put_back();
            }
            for _ in 0..2 {
                copied.window.act(Action::Save(None));
            }
            let results = copied.ends();
            let what = format!("{held_up:?}, {is_put_back}: {results:?}");
            assert_eq!(fs::read(&copied.copy).unwrap(), b"mine one\n", "{what}");
            assert_eq!(results.len(), 2, "{what}");
            assert_eq!(results[0], SaveResult::Saved, "{what}");
            let window = &mut copied.window;
            window.act(Action::Switch(window.tab("notes.txt")));
            assert_eq!(window.text(), "mine more one\n", "{what}");
            assert_eq!(window.local.tab.screen.modified, !is_put_back, "{what}");
            if is_put_back {
                assert_eq!(results[1], SaveResult::Saved, "{what}");
                assert_eq!(copied.file(), "mine more one\n", "{what}");
            } else {
                assert!(matches!(results[1], SaveResult::Conflict(_)), "{what}");
                assert_eq!(copied.file(), "theirs\n", "{what}");
            }
            copied.window.close();
        }
    }
}

/// When nothing was typed since, the copy has all of it. Another Save does not ask about
/// the same conflict again, and the tab gets the text of the others.
#[test]
fn a_save_of_what_the_copy_has_is_nothing_more() {
    let Some(setup) = Setup::new() else { return };
    for held_up in EACH {
        let mut copied = Copied::new(&setup, held_up);
        copied.window.act(Action::Save(None));
        let results = copied.ends();
        assert_eq!(results, [SaveResult::Saved], "{held_up:?}");
        let window = &mut copied.window;
        window.act(Action::Switch(window.tab("notes.txt")));
        window.until("not reloaded", |window| window.text() == "theirs\n");
        assert!(!window.local.tab.screen.modified);
        assert_eq!(fs::read(&copied.copy).unwrap(), b"mine one\n");
        copied.window.close();
    }
}

/// A copy that can not be written is no reason to leave out the Save behind it.
#[test]
fn a_copy_that_fails_leaves_the_save_behind_it() {
    let Some(setup) = Setup::new() else { return };
    for held_up in [HeldUp::Away, HeldUp::Behind] {
        let mut copied = Copied::new(&setup, held_up);
        fs::write(&copied.copy, "another one\n").unwrap();
        copied.window.insert("more ");
        copied.put_back();
        copied.window.act(Action::Save(None));
        let results = copied.ends();
        assert_eq!(
            results,
            [SaveResult::Failed, SaveResult::Saved],
            "{held_up:?}"
        );
        assert_eq!(fs::read(&copied.copy).unwrap(), b"another one\n");
        assert_eq!(copied.file(), "mine more one\n");
        copied.window.close();
    }
}

impl Copied<'_> {
    /// Save All tells what came of the file. The copy is told for itself.
    #[track_caller]
    fn save_all(&mut self) -> Arc<SaveAllReport> {
        self.window.inbox.try_iter().for_each(drop);
        self.window.act(Action::SaveAll);
        self.goes_on();
        let mut found = None;
        self.window.until("Save All did not end", |window| {
            found = window.inbox.try_iter().find_map(|event| match event {
                Event::SavedAll(None, report) => Some(report),
                _ => None,
            });
            found.is_some()
        });
        found.unwrap()
    }
}

/// Save All counts what is in the file, and not what is only in the copy.
#[test]
fn save_all_does_not_take_a_copy_for_the_file() {
    let Some(setup) = Setup::new() else { return };
    for held_up in EACH {
        for asks_before in [false, true] {
            let mut copied = Copied::new(&setup, held_up);
            copied.window.insert("more ");
            if asks_before {
                copied.window.act(Action::Save(None));
            }
            let report = copied.save_all();
            let what = format!("{held_up:?}, {asks_before}: {report:?}");
            let left: Vec<_> = report.left.iter().map(|left| &*left.label).collect();
            assert_eq!(left, ["notes.txt"], "{what}");
            let others = usize::from(held_up == HeldUp::Behind);
            assert!(report.saved <= others, "{what}");
            assert_eq!(copied.file(), "theirs\n", "{what}");
            assert_eq!(fs::read(&copied.copy).unwrap(), b"mine one\n", "{what}");
            copied.window.close();
        }
    }
}

/// When the copy has everything, there is nothing left to save, and no conflict to tell.
#[test]
fn save_all_waits_for_a_copy_that_has_everything() {
    let Some(setup) = Setup::new() else { return };
    for held_up in EACH {
        let mut copied = Copied::new(&setup, held_up);
        let report = copied.save_all();
        assert!(report.left.is_empty(), "{held_up:?}: {report:?}");
        let others = usize::from(held_up == HeldUp::Behind);
        assert!(report.saved <= others, "{held_up:?}: {report:?}");
        let window = &mut copied.window;
        window.act(Action::Switch(window.tab("notes.txt")));
        assert_eq!(window.text(), "theirs\n", "{held_up:?}");
        assert!(!window.local.tab.screen.modified, "{held_up:?}");
        copied.window.close();
    }
}

/// Save in the question of a close is over when the file is saved, and not when its copy
/// is.
#[test]
fn a_close_with_save_does_not_take_a_copy_for_the_file() {
    let Some(setup) = Setup::new() else { return };
    for held_up in EACH {
        for is_put_back in [false, true] {
            let mut copied = Copied::new(&setup, held_up);
            copied.window.insert("more ");
            if is_put_back {
                copied.put_back();
            }
            let window = &mut copied.window;
            let close = After::Close(window.tab("notes.txt"));
            window.act(Action::Guard(close));
            window.inbox.try_iter().for_each(drop);
            window.act(Action::SaveGuard(close, None));
            copied.goes_on();
            let mut heard = Vec::new();
            copied.window.until("no answer", |window| {
                heard.extend(window.inbox.try_iter().filter_map(|event| match event {
                    Event::Guard(_, _, is_dirty) => Some(format!("asked: {is_dirty}")),
                    Event::Saved(_, SaveResult::Conflict(_), _) => Some("conflict".into()),
                    Event::GuardSaveStopped(_) => Some("stays open".into()),
                    _ => None,
                }));
                window.local.saves.is_empty() && window.local.saving.is_none()
            });
            let what = format!("{held_up:?}, {is_put_back}: {heard:?}");
            assert_eq!(fs::read(&copied.copy).unwrap(), b"mine one\n", "{what}");
            let file = copied.file();
            // A close does not wait for a server that is away.
            let mut expected = match held_up {
                HeldUp::Away => vec!["stays open"],
                _ => vec![],
            };
            if is_put_back {
                assert_eq!(file, "mine more one\n", "{what}");
                if held_up != HeldUp::Away {
                    expected.push("asked: false");
                }
            } else {
                assert_eq!(file, "theirs\n", "{what}");
                expected.push("conflict");
            }
            assert_eq!(heard, expected, "{what}");
            copied.window.close();
        }
    }
}

/// What the user asks for in the short time in which the copy is there and the text of the
/// others is on its way into the tab.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Asks {
    Save,
    SaveAll,
    Close,
    Quit,
}

impl Copied<'_> {
    /// Wait until the copy is there. The tab is about to be loaded again then.
    #[track_caller]
    fn is_copied(&mut self) -> TabId {
        let window = &mut self.window;
        let notes = window.tab("notes.txt");
        window.until("no copy", |window| !window.results().is_empty());
        assert_eq!(fs::read(&self.copy).unwrap(), b"mine one\n");
        assert!(window.local.is_copying(notes) && !window.local.save_in_progress(notes));
        window.act(Action::Switch(notes));
        assert_eq!(window.text(), "mine one\n");
        notes
    }
}

/// The copy has all that the tab has, also until the tab has the text of the others. So
/// nobody is asked about the same conflict again, and a close goes on when that is there.
#[test]
fn a_save_before_the_tab_is_loaded_again_is_nothing_more() {
    let Some(setup) = Setup::new() else { return };
    let each = [Asks::Save, Asks::SaveAll, Asks::Close, Asks::Quit];
    let each =
        each.map(|asks| [None, Some(HeldUp::Runs), Some(HeldUp::Behind)].map(|at| (asks, at)));
    for (asks, held_up) in each.into_iter().flatten() {
        let what = format!("{asks:?}, {held_up:?}");
        let mut copied = Copied::new(&setup, held_up.unwrap_or(HeldUp::Runs));
        let notes = match held_up {
            None => copied.is_copied(),
            Some(_) => copied.window.tab("notes.txt"),
        };
        let window = &mut copied.window;
        window.act(Action::Switch(notes));
        let asks_before = |window: &mut Window, after| {
            window.act(Action::Guard(after));
            let mut asked = window.inbox.try_iter();
            let is_asked = asked.any(|event| matches!(event, Event::Guard(_, _, true)));
            assert!(is_asked, "{what}");
            window.act(Action::SaveGuard(after, None));
        };
        match asks {
            Asks::Save => window.act(Action::Save(None)),
            Asks::SaveAll => window.act(Action::SaveAll),
            Asks::Close => asks_before(window, After::Close(notes)),
            Asks::Quit => asks_before(window, After::QuitTab(notes)),
        }
        // There is the copy, and no save beside it.
        let running = window.local.saving.iter().map(|save| &save.intent);
        let saves = running.chain(&window.local.saves);
        let saves = saves.filter(|save| save.tab == notes).count();
        assert_eq!(saves, held_up.iter().len(), "{what}");
        let expected = match asks {
            Asks::Save => None,
            Asks::SaveAll => Some("left: 0"),
            Asks::Close | Asks::Quit => Some("asked: false"),
        };
        let mut heard = Vec::new();
        window.until("not over", |window| {
            heard.extend(window.inbox.try_iter().filter_map(|event| match event {
                Event::Guard(_, _, is_dirty) => Some(format!("asked: {is_dirty}")),
                Event::GuardSaveStopped(_) => Some("stays open".into()),
                Event::Saved(_, SaveResult::Saved, _) => None,
                Event::Saved(_, result, text) => Some(format!("{result:?}: {text}")),
                Event::SavedAll(_, report) => Some(format!("left: {}", report.left.len())),
                Event::Failure(text) => Some(text),
                _ => None,
            }));
            !window.local.is_copying(notes) && heard.len() >= expected.iter().len()
        });
        assert_eq!(heard, Vec::from_iter(expected), "{what}");
        window.act(Action::Switch(notes));
        assert_eq!(window.text(), "theirs\n", "{what}");
        assert!(!window.local.tab.screen.modified, "{what}");
        assert!(window.local.waiting_guard.is_none(), "{what}");
        assert_eq!(copied.file(), "theirs\n", "{what}");
        copied.window.close();
    }
}

/// The text of the others can not come while the server is away. A close does not wait for
/// that, and the tab gets it later.
#[test]
fn a_close_does_not_wait_for_a_server_to_load_a_tab_again() {
    let Some(setup) = Setup::new() else { return };
    for quits in [false, true] {
        let mut copied = Copied::new(&setup, HeldUp::Runs);
        let files = copied.window.files();
        let cut = files.clone();
        files.at_each_step(move |step| {
            if step == Step::Look {
                cut.cut();
            }
            Ok(())
        });
        let notes = copied.is_copied();
        let window = &mut copied.window;
        let after = match quits {
            false => After::Close(notes),
            true => After::QuitTab(notes),
        };
        let asked = window.hear(Action::Guard(after));
        assert!(matches!(asked, Heard::Question(_)), "{quits}: {asked:?}");
        window.inbox.try_iter().for_each(drop);
        window.act(Action::SaveGuard(after, None));
        window.until("not cut", |window| window.away().is_some());
        setup.remote.server.go();
        let heard = window.heard();
        match quits {
            false => assert_eq!(heard, Heard::LetGo),
            true => assert!(matches!(heard, Heard::Question(_)), "{heard:?}"),
        }
        assert_eq!(window.text(), "mine one\n", "{quits}");
        window.come_back(&setup);
        window.act(Action::Switch(notes));
        window.until("not loaded again", |window| window.text() == "theirs\n");
        assert!(!window.local.tab.screen.modified, "{quits}");
        copied.window.close();
    }
}

/// A Save As in that time reads the text that the tab has. So the tab keeps it, and is the
/// new file then. The saves behind it have their turn.
#[test]
fn a_save_as_before_the_tab_is_loaded_again_keeps_its_text() {
    let Some(setup) = Setup::new() else { return };
    let new = setup.remote.path("new.txt");
    let mut copied = Copied::new(&setup, HeldUp::Runs);
    let notes = copied.is_copied();
    let window = &mut copied.window;
    let goes_on = Arc::new(AtomicBool::new(false));
    let may_go = goes_on.clone();
    window.files().at_each_step(move |step| {
        while step == Step::Create && !may_go.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    });
    window.act(Action::Save(Some(new.clone())));
    assert!(window.local.saving_for(notes));
    window.until("the others have no text", |window| {
        !window.local.is_copying(notes)
    });
    let said = format!(
        "Saved copy to {}. Later local work is still in this Tab.",
        copied.copy.display()
    );
    assert_eq!(window.message(), said);
    window.act(Action::Switch(window.tab("big.txt")));
    window.insert("x ");
    window.act(Action::Save(None));
    window.told();
    goes_on.store(true, Ordering::Release);
    window.saved();
    assert_eq!(window.told(), [""; 0]);
    let big = setup.remote.path("big.txt");
    assert_eq!(fs::read(&big).unwrap(), b"x big\n");
    assert_eq!(fs::read(&new).unwrap(), b"mine one\n");
    window.act(Action::Switch(window.tab("new.txt")));
    assert_eq!(window.text(), "mine one\n");
    assert!(!window.local.tab.screen.modified);
    assert_eq!(copied.file(), "theirs\n");
    copied.window.close();
}

/// A server that stops answering twice ends the tries of a copy. That is not what came of
/// the file of the tab: this has its own try, also in a Save All.
#[test]
fn a_copy_that_is_given_up_leaves_the_save_behind_it() {
    let Some(setup) = Setup::new() else { return };
    for saves_all in [false, true] {
        let mut copied = Copied::new(&setup, HeldUp::Away);
        copied.window.insert("more ");
        copied.put_back();
        let window = &mut copied.window;
        window.results();
        window.act(match saves_all {
            false => Action::Save(None),
            true => Action::SaveAll,
        });
        setup.remote.server.come_back();
        let ends = Ends::of(window);
        for _ in 0..document::UNANSWERED {
            ends.at(Step::Room, End::Server);
            window.is_cut();
        }
        let mut heard = Vec::new();
        ends.nowhere();
        window.until("not over", |window| {
            heard.extend(window.inbox.try_iter().filter_map(|event| match event {
                Event::Saved(_, result, text) => Some(format!("{result:?}: {text}")),
                Event::SavedAll(None, report) => Some(format!("{report:?}")),
                _ => None,
            }));
            heard.len() > 1
        });
        let what = format!("{saves_all}: {heard:?}");
        assert_eq!(heard[0], format!("Failed: {GIVEN_UP}"), "{what}");
        if saves_all {
            assert!(heard[1].contains("saved: 1"), "{what}");
        } else {
            assert_eq!(heard[1], "Saved: Saved notes.txt to web1", "{what}");
        }
        assert!(!copied.copy.exists(), "{what}");
        assert_eq!(copied.file(), "mine more one\n", "{what}");
        copied.window.close();
    }
}

/// A Save As that waits is for another file than the save before it, so it has its turn
/// whatever becomes of that one.
#[test]
fn a_save_as_has_its_turn_after_a_save_that_fails() {
    let Some(setup) = Setup::new() else { return };
    let new = setup.remote.path("new.txt");
    for is_cut in [false, true] {
        let _ = fs::remove_file(&new);
        let notes = setup.remote.write("notes.txt", b"one\n");
        let mut window = setup.window();
        window.open(&[&notes]);
        window.insert("mine ");
        if is_cut {
            cut_off_at(&mut window, &setup, Step::Swap, Action::Save(None));
        } else {
            let files = window.connections.hold(&web1()).files().unwrap();
            let saves = AtomicUsize::new(0);
            files.at_each_step(move |step| {
                if step == Step::Room && saves.fetch_add(1, Ordering::Relaxed) == 0 {
                    return Err(io::Error::other("no room").into());
                }
                Ok(())
            });
            window.act(Action::Save(None));
        }
        window.act(Action::Save(Some(new.clone())));
        window.results();
        if is_cut {
            fs::write(&notes, "theirs\n").unwrap();
            window.come_back(&setup);
        }
        window.saved();
        let results = window.results();
        let [(_, first), (_, SaveResult::Saved)] = &results[..] else {
            panic!("{is_cut}: {results:?}");
        };
        assert_ne!(*first, SaveResult::Saved, "{is_cut}");
        assert_eq!(fs::read(&new).unwrap(), b"mine one\n", "{is_cut}");
        let there: &[u8] = if is_cut { b"theirs\n" } else { b"one\n" };
        assert_eq!(fs::read(&notes).unwrap(), there, "{is_cut}");
        assert_eq!(window.tabs(), ["new.txt"], "{is_cut}");
        assert!(!window.local.tab.screen.modified, "{is_cut}");
        window.close();
    }
}

/// The same when that save does not even begin. Another window gives the file a new name
/// just as the server is back, and this window has not seen it yet.
#[test]
fn a_save_as_has_its_turn_after_a_save_that_does_not_begin() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let new = setup.remote.path("new.txt");
    let mut window = setup.window();
    window.open(&[&notes]);
    let mut other = setup.window();
    other.open_folder(&web1(), notes.parent().unwrap());
    other.settled();
    window.insert("mine ");
    cut_off_at(&mut window, &setup, Step::Swap, Action::Save(None));
    window.act(Action::Save(Some(new.clone())));
    assert_eq!(window.local.saves.len(), 2);
    window.local.hold_look();
    other.until("not lost", |other| other.away().is_some());
    other.come_back(&setup);
    other.request(rename(&notes, "moved.txt"));
    let (answer, _) = other.answer();
    let moved = setup.remote.path("moved.txt");
    assert!(moved.exists(), "{answer:?}");
    window.results();
    window.come_back(&setup);
    window.saved();
    window.local.release_look();
    let results = window.results();
    let is_right = matches!(
        results[..],
        [(_, SaveResult::Failed), (_, SaveResult::Saved)]
    );
    assert!(is_right, "{results:?}");
    assert_eq!(fs::read(&new).unwrap(), b"mine one\n");
    assert_eq!(fs::read(&moved).unwrap(), b"one\n");
    other.close();
    window.close();
}
