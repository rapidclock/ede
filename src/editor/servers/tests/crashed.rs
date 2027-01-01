//! Unsaved edits to files of a server after an ede that was killed.

use super::{entries::rename, *};
use crate::{document::IoPoint, editor::backup::tests::Disk};

impl Window {
    /// Wait until the disk has all that there is to back up.
    #[track_caller]
    pub(super) fn back_up(&mut self) {
        self.local.backups.hurry();
        self.local.poll_background();
        self.until("no backup", |window| window.local.backups.is_settled());
    }

    /// End as with `kill -9`.
    pub(super) fn kill(self) {
        self.local.kill(|| {});
        std::mem::forget((self.inbox, self.connections));
    }

    fn saved_as(&mut self) -> SaveResult {
        self.results();
        self.act(Action::Save(None));
        self.until("not saved", |window| {
            window.local.saving.is_none() && window.local.saves.is_empty()
        });
        self.results().pop().unwrap().1
    }
}

/// What a tab of a file on the server says when its edits are back.
const RESTORED: &str = "Restored your kept edits to notes.txt";

/// Edit `notes.txt` and kill ede once that is backed up.
fn crashed(setup: &Setup, is_away: bool) -> PathBuf {
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    if is_away {
        window.lose(setup);
    }
    window.insert("mine ");
    window.back_up();
    window.kill();
    if is_away {
        setup.remote.server.come_back();
    }
    notes
}

/// C2: the edits wait for their server after a crash, as those that were kept at
/// Quit. Nothing of the file has changed.
#[test]
fn edits_to_a_file_of_a_server_come_back() {
    for is_away in [false, true] {
        let Some(setup) = Setup::new() else { return };
        let notes = crashed(&setup, is_away);
        assert_eq!(fs::read(&notes).unwrap(), b"one\n");

        let mut window = setup.next_window();
        assert_eq!(window.sessions(), 2);
        let page = window.local.unconnected().unwrap();
        assert!(page.has_kept);
        assert_eq!(page.kept, 1);
        // Its text can be had without the server.
        let copy = setup.profile.path().join("copy.txt");
        let tab = window.tab("notes.txt");
        window.act(Action::SaveCopy(tab, copy.clone()));
        window.until("no copy", |_| copy.exists());
        assert_eq!(fs::read_to_string(&copy).unwrap(), "mine one\n");

        window.connect();
        assert_eq!(window.message(), RESTORED);
        assert_eq!(window.text(), "mine one\n");
        assert!(window.local.tab.screen.modified);
        assert_eq!(window.saved_as(), SaveResult::Saved);
        assert_eq!(fs::read(&notes).unwrap(), b"mine one\n");
        window.close();
        assert!(setup.is_clean());
    }
}

/// C2: the file changed on the server meanwhile. Save asks, and Overwrite is the
/// user's decision.
#[test]
fn a_file_that_changed_since_the_crash_is_not_written_over() {
    let Some(setup) = Setup::new() else { return };
    let notes = crashed(&setup, false);
    fs::write(&notes, "theirs\n").unwrap();
    let mut window = setup.next_window();
    window.connect();
    assert_eq!(
        window.message(),
        format!("{RESTORED}. The file changed on web1 meanwhile, Save asks before it replaces it.")
    );
    assert_eq!(window.text(), "mine one\n");
    let SaveResult::ChangedMeanwhile(conflict, _) = window.saved_as() else {
        panic!("no warning: {}", window.message());
    };
    assert_eq!(fs::read(&notes).unwrap(), b"theirs\n");
    window.results();
    window.act(Action::Overwrite(conflict));
    window.until("not saved", |window| {
        window.local.saving.is_none() && window.local.saves.is_empty()
    });
    assert_eq!(window.results().pop().unwrap().1, SaveResult::Saved);
    assert_eq!(fs::read(&notes).unwrap(), b"mine one\n");
    window.close();
    assert!(setup.is_clean());
}

/// C6: a crash after a save that was cut off at one of its steps. ede knows its own
/// text in the file, with and without more that was typed since.
#[test]
fn a_crash_after_a_save_that_was_cut_off_is_no_change_by_others() {
    for at in [Step::Swap, Step::Confirm] {
        for typed in [false, true] {
            let what = format!("{at:?}, typed: {typed}");
            let Some(setup) = Setup::new() else { return };
            let notes = setup.remote.write("notes.txt", b"one\n");
            let mut window = setup.window();
            window.open(&[&notes]);
            window.insert("mine ");
            cut_off_at(&mut window, &setup, at, Action::Save(None));
            if typed {
                window.insert("more ");
            }
            window.back_up();
            window.kill();
            setup.remote.server.come_back();
            let happened = at == Step::Confirm;
            let there: &[u8] = if happened { b"mine one\n" } else { b"one\n" };
            assert_eq!(fs::read(&notes).unwrap(), there, "{what}");

            let mut window = setup.next_window();
            window.connect();
            let text = if typed {
                "mine more one\n"
            } else {
                "mine one\n"
            };
            assert_eq!(window.text(), text, "{what}");
            let expected = match happened && !typed {
                true => "notes.txt on web1 already has your kept edits",
                false => RESTORED,
            };
            assert_eq!(window.message(), expected, "{what}");
            if typed || !happened {
                assert_eq!(window.saved_as(), SaveResult::Saved, "{what}");
            }
            assert_eq!(fs::read_to_string(&notes).unwrap(), text, "{what}");
            window.close();
            assert!(setup.is_clean(), "{what}");
        }
    }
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
            let notes = setup.remote.write("notes.txt", b"one\n");
            let mut window = setup.window();
            window.open(&[&notes]);
            window.insert("mine ");
            let is_discarded = Arc::new(AtomicBool::new(!runs));
            if runs {
                let files = window.connections.hold(&web1()).files().unwrap();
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
                window.until("not there", |_| fs::read(&notes).unwrap() == b"mine one\n");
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
            let there: &[u8] = match at {
                Step::Swap => b"one\n",
                _ => b"mine one\n",
            };
            assert_eq!(fs::read(&notes).unwrap(), there, "{what}");
            if typed {
                window.insert("more ");
            }
            assert_eq!(window.saved_as(), SaveResult::Saved, "{what}");
            let text = if typed {
                "mine more one\n"
            } else {
                "mine one\n"
            };
            assert_eq!(fs::read_to_string(&notes).unwrap(), text, "{what}");
            assert!(!window.local.tab.screen.modified, "{what}");
            window.close();
            assert!(setup.is_clean(), "{what}");
        }
    }
}

/// C6: a crash during a Save As, with a profile that is slower than the server. The new
/// file has no name as long as the profile does not have its text.
#[test]
fn a_crash_during_a_save_as_is_no_change_by_others() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let other = setup.remote.path("other.txt");
    let disk = Arc::new(Disk::default());
    let mut window = setup.window_of(Options {
        faults: Some(disk.clone()),
        interval: Duration::from_secs(3_600),
        ..setup.options()
    });
    window.open(&[&notes]);
    window.insert("mine ");
    window.back_up();
    window.insert("more ");
    let is_there = Arc::new(AtomicUsize::new(0));
    let seen = is_there.clone();
    let files = window.connections.hold(&web1()).files().unwrap();
    files.at_each_step(move |step| {
        seen.fetch_add(usize::from(step == Step::Sync), Ordering::Relaxed);
        Ok(())
    });
    disk.hold(IoPoint::BackupFiles);
    window.act(Action::Save(Some(other.clone())));
    window.until("no whole text", |_| {
        is_there.load(Ordering::Relaxed) == 1 && disk.is_held()
    });
    let end = Instant::now() + Duration::from_millis(300);
    window.until("no end", |_| Instant::now() >= end);
    assert!(!other.exists(), "{}", window.message());
    assert_eq!(window.results(), []);
    window.local.kill(|| {
        files.cut();
        disk.die();
    });
    std::mem::forget((window.inbox, window.connections));

    let mut window = setup.next_window();
    window.connect();
    assert_eq!(window.tabs(), ["notes.txt"]);
    assert_eq!(window.message(), RESTORED);
    assert_eq!(window.text(), "mine one\n");
    assert_eq!(window.saved_as(), SaveResult::Saved);
    assert_eq!(fs::read(&notes).unwrap(), b"mine one\n");
    window.close();
    assert!(setup.is_clean());
}

/// C5: ede is killed at Keep Edits, or once the profile has the edits, or at the end of
/// Quit. The edits come back once.
#[test]
fn a_crash_beside_keep_edits_brings_them_back_once() {
    for (is_kept, is_done) in [(false, false), (true, false), (true, true)] {
        let Some(setup) = Setup::new() else { return };
        let notes = setup.remote.write("notes.txt", b"one\n");
        let mut window = setup.window();
        window.open(&[&notes]);
        window.lose(&setup);
        window.insert("mine ");
        window.back_up();
        let after = After::QuitTab(window.tab("notes.txt"));
        window.act(Action::Guard(after));
        window.act(Action::KeepEdits(after));
        if is_kept {
            window.until("not kept", |window| {
                let mut events = window.inbox.try_iter();
                events.any(|event| matches!(event, Event::Proceed(..)))
            });
        }
        if is_done {
            let _ = window.local.finish_shared_quit(1);
        }
        window.kill();
        setup.remote.server.come_back();

        let mut window = setup.next_window();
        assert_eq!(window.sessions(), 2, "{is_kept} {is_done}");
        window.connect();
        assert_eq!(window.text(), "mine one\n");
        window.undo_all();
        assert_eq!(window.text(), "one\n");
    }
}

/// C2: a file that was renamed in ede is the same file after a crash.
#[test]
fn a_renamed_file_keeps_its_edits() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let notes = site.join("notes.txt");
    window.open(&[&notes]);
    window.insert("mine ");
    window.back_up();
    let renamed = notes.with_file_name("renamed.txt");
    assert_eq!(
        window.entry(rename(&notes, "renamed.txt")),
        Ok(renamed.clone())
    );
    window.back_up();
    window.kill();
    let mut window = setup.next_window();
    window.connect();
    assert_eq!(window.tabs(), ["renamed.txt"]);
    assert_eq!(window.message(), "Restored your kept edits to renamed.txt");
    assert_eq!(window.text(), "mine one\n");
    assert_eq!(window.saved_as(), SaveResult::Saved);
    assert_eq!(fs::read(&renamed).unwrap(), b"mine one\n");
    assert!(!notes.exists());
}

impl Window {
    fn undo_all(&mut self) {
        let command = Action::Command(crate::command::Command::Undo);
        self.local.action(command).unwrap();
    }
}

impl Setup {
    /// Whether nothing of a text is left in the profile, once ede has started again.
    fn is_clean(&self) -> bool {
        self.window().close();
        let root = self.options().root;
        let mut instances = fs::read_dir(root.join("instances")).unwrap();
        instances.all(|instance| {
            let path = instance.unwrap().path();
            let work = fs::read_dir(path.join("work"));
            !path.join("backup").exists() && work.is_ok_and(|mut work| work.next().is_none())
                || !path.join("work").exists()
        })
    }
}

/// C5, C7: to keep at Quit what was typed after the restored edits were undone is a
/// decision about both. A crash is none.
#[test]
fn what_is_kept_ends_undone_edits() {
    for keeps in [false, true] {
        let Some(setup) = Setup::new() else {
            return;
        };
        crashed(&setup, false);
        let mut window = setup.next_window();
        window.connect();
        assert_eq!(window.text(), "mine one\n");
        window.act(Action::Command(Command::Undo));
        window.insert("x ");
        window.back_up();
        if keeps {
            window.lose(&setup);
            let after = After::QuitTab(window.tab("notes.txt"));
            window.act(Action::Guard(after));
            window.act(Action::KeepEdits(after));
            window.until("not kept", |window| {
                let mut events = window.inbox.try_iter();
                events.any(|event| matches!(event, Event::Proceed(..)))
            });
        }
        window.kill();
        if keeps {
            setup.remote.server.come_back();
        }
        let window = setup.next_window();
        let shared = window.local.shared.as_ref().unwrap();
        let kept = shared.profile().call(|registry| {
            let sessions: Vec<_> = registry.page(None)?.iter().map(|row| row.id).collect();
            registry.kept_in(&sessions)
        });
        let kept: usize = kept.unwrap().iter().sum();
        assert_eq!(kept, if keeps { 1 } else { 2 });
    }
}

/// C10: a sleeping tab whose undo history is lost while its server is away has its edits
/// in the backup. They can not be kept at Quit before the server is back, and ede says
/// so.
#[test]
fn a_lost_tab_waits_for_its_server() {
    for is_restored in [false, true] {
        let Some(setup) = Setup::new() else {
            return;
        };
        let mut window = if is_restored {
            crashed(&setup, false);
            let mut window = setup.next_window();
            window.connect();
            window
        } else {
            let notes = setup.remote.write("notes.txt", b"one\n");
            let mut window = setup.window();
            window.open(&[&notes]);
            window.insert("mine ");
            window
        };
        assert_eq!(window.text(), "mine one\n");
        let tab = window.tab("notes.txt");
        let other = setup.remote.write("other.txt", b"other\n");
        window.open(&[&other]);
        assert_eq!(window.local.put_to_sleep(&[tab]), 1);
        let work = window.local.shared.as_ref().unwrap().work().to_owned();
        for folder in fs::read_dir(work).unwrap() {
            let folder = folder.unwrap().path();
            // Only what sleeps has that.
            if folder.join("view").exists() {
                fs::write(folder.join("history"), "").unwrap();
            }
        }
        window.lose(&setup);
        let reason = "notes.txt is opened again with its edits when web1 is back";
        for _ in 0..2 {
            assert_eq!(window.keep_of(tab), Err(reason.to_owned()));
        }
        setup.remote.server.come_back();
        window.act(Action::Switch(tab));
        window.until("not opened again", |window| {
            window.local.tab.screen.document.is_some()
        });
        assert_eq!(window.text(), "mine one\n");
    }
}
