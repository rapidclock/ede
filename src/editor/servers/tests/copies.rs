//! Saves beside the copy of a conflict. The copy is another file than that of the tab.

use super::*;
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
