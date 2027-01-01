use super::*;
use crate::document::{FaultInjector, IoPoint};
use std::sync::{Condvar, Mutex};

/// A disk of the profile that lets nobody pass at a point until ede is killed.
#[derive(Debug, Default)]
struct Slow {
    /// The point, and whether ede is dead.
    state: Mutex<(Option<IoPoint>, bool)>,
    changed: Condvar,
}

impl Slow {
    fn hold(&self, point: Option<IoPoint>) {
        self.state.lock().unwrap().0 = point;
        self.changed.notify_all();
    }
    fn die(&self) {
        self.state.lock().unwrap().1 = true;
        self.changed.notify_all();
    }
}

impl FaultInjector for Slow {
    fn check(&self, point: IoPoint) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        while state.0 == Some(point) && !state.1 {
            state = self.changed.wait(state).unwrap();
        }
        match state.1 {
            true => Err(io::Error::other("dead")),
            false => Ok(()),
        }
    }
}

/// F1: a crash right after a Save As on a server, while the backup of what it writes is
/// still on its way to a slow disk.
#[test]
fn f1_a_crash_after_save_as_on_a_server_is_no_change_by_others() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let other = setup.remote.path("other.txt");
    let disk = Arc::new(Slow::default());
    let mut window = setup.window_of(Options {
        faults: Some(disk.clone()),
        interval: Duration::from_secs(3_600),
        ..setup.options()
    });
    window.open(&[&notes]);
    window.insert("mine ");
    window.back_up();
    window.insert("more ");
    // The disk is slow from now on. A save waits for it.
    disk.hold(Some(IoPoint::BackupFiles));
    window.act(Action::Save(Some(other.clone())));
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end && !(window.local.saving.is_none() && window.local.saves.is_empty())
    {
        window.local.poll_background();
        thread::sleep(Duration::from_millis(1));
    }
    let published = fs::read_to_string(&other).ok();
    eprintln!("published while the backup was held up: {published:?}");
    eprintln!("told: {}", window.message());
    window.local.kill(|| disk.die());
    std::mem::forget((window.inbox, window.connections));

    let mut window = setup.next_window();
    window.connect();
    let (tabs, message, text) = (window.tabs(), window.message().to_owned(), window.text());
    eprintln!("after the crash: {tabs:?} {text:?} {message:?}");
    let result = window.saved_as();
    eprintln!("then Save: {result:?}");
    assert!(!message.contains("meanwhile"), "{message}");
}

/// F6: the server stops answering at the last step each time. ede looks after each of
/// them and sees that the text is not there.
#[test]
fn f6_a_save_that_hangs_at_its_last_step_each_time() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.insert("mine ");
    let hold = window.connections.hold(&web1());
    let connections = window.connections.clone();
    let looks = Arc::new(AtomicUsize::new(0));
    let uploads = Arc::new(AtomicUsize::new(0));
    let ends = || {
        let files = files_again(&connections, &hold);
        let end = files.clone();
        let (looks, uploads) = (looks.clone(), uploads.clone());
        files.at_each_step(move |step| {
            match step {
                Step::Arrived => drop(looks.fetch_add(1, Ordering::Relaxed)),
                Step::Write => drop(uploads.fetch_add(1, Ordering::Relaxed)),
                Step::Swap => {
                    // The server does not answer, and never does it.
                    end.give_up();
                    while !end.are_gone() {
                        thread::sleep(Duration::from_millis(1));
                    }
                }
                _ => {}
            }
            Ok(())
        });
    };
    ends();
    window.act(Action::Save(None));
    let mut tries = 0;
    for _ in 0..8 {
        window.until("not cut", |window| {
            window.away().is_some() && window.local.saving.is_none()
        });
        tries += 1;
        if !window.results().is_empty() {
            break;
        }
        ends();
    }
    eprintln!(
        "{tries} tries, {} looks, {} uploads, still waiting: {}, {:?}",
        looks.load(Ordering::Relaxed),
        uploads.load(Ordering::Relaxed),
        window.local.saves.len(),
        window.message()
    );
    assert_eq!(fs::read_to_string(&notes).unwrap(), "one\n");
    assert!(tries <= 3, "a save that is tried for ever");
}

/// F7: Save As of a file to another name is cut off at its last step. The user goes on
/// typing and saves, which is meant for the new name (see `gives_name`). Then the server
/// stops answering twice, and the Save As is given up.
#[test]
fn f7_a_save_behind_a_save_as_that_is_given_up() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let copy = setup.remote.path("copy.txt");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.insert("mine ");
    let hold = window.connections.hold(&web1());
    let connections = window.connections.clone();
    let ends = |at: Step, is_network: bool| {
        let files = files_again(&connections, &hold);
        let end = files.clone();
        files.at_each_step(move |step| {
            if step == at {
                if is_network {
                    end.cut();
                } else {
                    end.give_up();
                    while !end.are_gone() {
                        thread::sleep(Duration::from_millis(1));
                    }
                }
            }
            Ok(())
        });
    };
    let cut = |window: &mut Window| {
        window.until("not cut", |window| {
            window.away().is_some() && window.local.saving.is_none()
        });
    };
    // The server stops answering at the last step of the Save As.
    ends(Step::Swap, false);
    window.act(Action::Save(Some(copy.clone())));
    cut(&mut window);
    eprintln!(
        "1: {} waiting, {:?}",
        window.local.saves.len(),
        window.message()
    );
    // The user goes on and saves again, which is about copy.txt.
    window.insert("more ");
    window.act(Action::Save(None));
    window.local.poll_background();
    eprintln!(
        "2: {} waiting, {:?}",
        window.local.saves.len(),
        window.message()
    );
    window.results();
    // The look says that the text is not there. Then the server stops answering again.
    ends(Step::Room, false);
    cut(&mut window);
    eprintln!(
        "3: {} waiting, {:?}, {:?}",
        window.local.saves.len(),
        window.results(),
        window.message()
    );
    let files = files_again(&connections, &hold);
    files.at_each_step(|_| Ok(()));
    window.saved();
    eprintln!("4: {:?}, {:?}", window.results(), window.message());
    let text = fs::read_to_string(&notes).unwrap();
    eprintln!(
        "notes.txt: {text:?}, copy.txt: {:?}",
        fs::read_to_string(&copy).ok()
    );
    assert_eq!(text, "one\n", "the user has chosen another file");
}

/// F7, the older way: the user saves while the last try of a Save As runs, which is about
/// the new name as well. The Save As was never cut off at its swap.
#[test]
fn f7_b_a_save_during_the_last_try_of_a_save_as() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let copy = setup.remote.path("copy.txt");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.insert("mine ");
    let hold = window.connections.hold(&web1());
    let connections = window.connections.clone();
    let is_there = Arc::new(AtomicUsize::new(0));
    let may_go = Arc::new(AtomicUsize::new(0));
    let ends = |waits: bool| {
        let files = files_again(&connections, &hold);
        let end = files.clone();
        let (is_there, may_go) = (is_there.clone(), may_go.clone());
        files.at_each_step(move |step| {
            if step == Step::Room {
                is_there.fetch_add(1, Ordering::AcqRel);
                while waits && may_go.load(Ordering::Acquire) == 0 {
                    thread::sleep(Duration::from_millis(1));
                }
                end.give_up();
                while !end.are_gone() {
                    thread::sleep(Duration::from_millis(1));
                }
            }
            Ok(())
        });
    };
    let cut = |window: &mut Window| {
        window.until("not cut", |window| {
            window.away().is_some() && window.local.saving.is_none()
        });
    };
    ends(false);
    window.act(Action::Save(Some(copy.clone())));
    cut(&mut window);
    ends(true);
    window.until("no second try", |_| is_there.load(Ordering::Acquire) == 2);
    window.insert("more ");
    window.act(Action::Save(None));
    eprintln!("queued: {}", window.local.saves.len());
    may_go.store(1, Ordering::Release);
    cut(&mut window);
    eprintln!("{:?}, {:?}", window.results(), window.message());
    let files = files_again(&connections, &hold);
    files.at_each_step(|_| Ok(()));
    window.saved();
    eprintln!("{:?}, {:?}", window.results(), window.message());
    let text = fs::read_to_string(&notes).unwrap();
    eprintln!(
        "notes.txt: {text:?}, copy.txt: {:?}",
        fs::read_to_string(&copy).ok()
    );
    assert_eq!(text, "one\n", "the user has chosen another file");
}

/// G2: the text of a save has arrived. During the next try the link leads elsewhere for a
/// moment, and the network ends once more. Nobody has looked at the file.
#[test]
fn g2_a_link_that_leads_elsewhere_for_one_try() {
    let Some(setup) = Setup::new() else { return };
    let mine = setup.remote.write("a.txt", b"one\n");
    setup.remote.write("b.txt", b"other\n");
    let link = setup.remote.path("link.txt");
    let point_to = |name: &str| {
        let _ = fs::remove_file(&link);
        std::os::unix::fs::symlink(name, &link).unwrap();
    };
    point_to("a.txt");
    let mut window = setup.window();
    window.open(&[&link]);
    window.insert("mine ");
    let hold = window.connections.hold(&web1());
    let connections = window.connections.clone();
    let ends = |at: Step| {
        let files = files_again(&connections, &hold);
        let end = files.clone();
        files.at_each_step(move |step| {
            if step == at {
                end.cut();
            }
            Ok(())
        });
    };
    let cut = |window: &mut Window| {
        window.until("not cut", |window| {
            window.away().is_some() && window.local.saving.is_none()
        });
    };
    ends(Step::Confirm);
    window.act(Action::Save(None));
    cut(&mut window);
    assert_eq!(fs::read_to_string(&mine).unwrap(), "mine one\n");
    point_to("b.txt");
    ends(Step::Same);
    cut(&mut window);
    eprintln!(
        "uncertain: {:?}, {:?}",
        window.local.tab.uncertain.is_some(),
        window.message()
    );
    point_to("a.txt");
    let files = files_again(&connections, &hold);
    files.at_each_step(|_| Ok(()));
    window.saved();
    let results = window.results();
    eprintln!("{results:?}, {:?}", window.message());
    assert!(
        matches!(results.last(), Some((_, SaveResult::Saved))),
        "a conflict with the own text: {results:?}"
    );
}

/// H1: the network ends at two steps of one save, in every combination. Nothing is wrong
/// with the files, so the text arrives and there is no conflict.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Way {
    Save,
    SaveAs,
    Copy,
}

const STEPS: [Step; 13] = [
    Step::Arrived,
    Step::LookAgain,
    Step::Same,
    Step::Faithful,
    Step::Room,
    Step::Create,
    Step::Private,
    Step::Write,
    Step::Permissions,
    Step::Sync,
    Step::SameAgain,
    Step::Swap,
    Step::Confirm,
];

/// `again`: the user types on after the first cut and saves once more.
fn h1_cut_twice(way: Way, again: bool) {
    let mut bad = Vec::new();
    let (mut runs, mut cuts) = (0, 0);
    for first in &STEPS[2..] {
        for second in &STEPS {
            let Some(setup) = Setup::new() else { return };
            let notes = setup.remote.write("notes.txt", b"one\n");
            let copy = setup.remote.path("copy.txt");
            let mut window = setup.window();
            window.open(&[&notes]);
            window.insert("mine ");
            let action = match way {
                Way::Save => Action::Save(None),
                Way::SaveAs => Action::Save(Some(copy.clone())),
                Way::Copy => {
                    fs::write(&notes, "theirs\n").unwrap();
                    window.results();
                    window.act(Action::Save(None));
                    window.saved();
                    let results = window.results();
                    let [(_, SaveResult::Conflict(conflict))] = results[..] else {
                        panic!("{results:?}");
                    };
                    Action::SaveConflictCopy(conflict, copy.clone())
                }
            };
            let hold = window.connections.hold(&web1());
            let connections = window.connections.clone();
            let is_cut = Arc::new(AtomicUsize::new(0));
            let ends = |at: Option<Step>| {
                let files = files_again(&connections, &hold);
                let end = files.clone();
                let is_cut = is_cut.clone();
                files.at_each_step(move |step| {
                    if Some(step) == at {
                        is_cut.fetch_add(1, Ordering::AcqRel);
                        end.cut();
                    }
                    Ok(())
                });
            };
            let idle = |window: &mut Window| {
                window.until("not idle", |window| {
                    window.local.saving.is_none()
                        && (window.local.saves.is_empty() || window.away().is_some())
                });
            };
            ends(Some(*first));
            window.act(action);
            idle(&mut window);
            if is_cut.load(Ordering::Acquire) == 0 {
                // This save has no such step.
                window.close();
                break;
            }
            if again {
                window.insert("more ");
                window.act(Action::Save(None));
            }
            ends(Some(*second));
            idle(&mut window);
            // The original is loaded again after a copy, and that can be cut too.
            let mut calm = Instant::now();
            window.until("not over", |window| {
                if window.away().is_some() {
                    ends(None);
                }
                let local = &window.local;
                let is_over = local.saving.is_none()
                    && local.saves.is_empty()
                    && !local.tab.screen.loading
                    && local.opening.is_none()
                    && window.away().is_none();
                if !is_over {
                    calm = Instant::now();
                }
                calm.elapsed() > Duration::from_millis(if way == Way::Copy { 80 } else { 5 })
            });
            cuts += usize::from(is_cut.load(Ordering::Acquire) == 2);
            window.settled();
            runs += 1;
            let new: &[u8] = if again {
                b"mine more one\n"
            } else {
                b"mine one\n"
            };
            let (old, names): (&[u8], &[&str]) = match way {
                Way::Save => (new, &["notes.txt"]),
                Way::SaveAs => (b"one\n", &["copy.txt", "notes.txt"]),
                Way::Copy => (b"theirs\n", &["copy.txt", "notes.txt"]),
            };
            let results = window.results();
            let last = results.last().map(|(_, result)| result.clone());
            let is_right = fs::read(&notes).unwrap() == old
                && (way == Way::Save || fs::read(&copy).is_ok_and(|text| text == new))
                && setup.remote.names() == names
                && last == Some(SaveResult::Saved)
                && results
                    .iter()
                    .all(|(_, result)| *result == SaveResult::Saved)
                && window.local.tab.uncertain.is_none()
                && !window.local.tab.screen.modified;
            if !is_right {
                bad.push(format!(
                    "{first:?}, {second:?}: notes {:?}, copy {:?}, {:?}, {results:?}, {:?}",
                    fs::read_to_string(&notes).ok(),
                    fs::read_to_string(&copy).ok(),
                    setup.remote.names(),
                    window.message(),
                ));
            }
            window.close();
        }
    }
    eprintln!("{way:?} {again}: {runs} runs, {cuts} with two cuts");
    assert!(bad.is_empty(), "{way:?} {again}:\n{}", bad.join("\n"));
}

#[test]
fn h1_a_save_cut_twice() {
    h1_cut_twice(Way::Save, false);
}

#[test]
fn h1_a_save_cut_twice_with_another_behind_it() {
    h1_cut_twice(Way::Save, true);
}

#[test]
fn h1_a_save_as_cut_twice() {
    h1_cut_twice(Way::SaveAs, false);
}

#[test]
fn h1_a_save_as_cut_twice_with_a_save_behind_it() {
    h1_cut_twice(Way::SaveAs, true);
}

#[test]
fn h1_a_copy_cut_twice() {
    h1_cut_twice(Way::Copy, false);
}

/// H2: the same, where the server does not answer at one of the steps or at both.
fn h2_silent(way: Way, silent: [bool; 2]) {
    let mut bad = Vec::new();
    let (mut runs, mut cuts, mut given_up) = (0, 0, 0);
    for first in &STEPS[2..] {
        for second in &STEPS {
            let Some(setup) = Setup::new() else { return };
            let notes = setup.remote.write("notes.txt", b"one\n");
            let copy = setup.remote.path("copy.txt");
            let mut window = setup.window();
            window.open(&[&notes]);
            window.insert("mine ");
            let action = Action::Save((way == Way::SaveAs).then(|| copy.clone()));
            let hold = window.connections.hold(&web1());
            let connections = window.connections.clone();
            let is_cut = Arc::new(AtomicUsize::new(0));
            let ends = |at: Option<Step>, is_silent: bool| {
                let files = files_again(&connections, &hold);
                let end = files.clone();
                let is_cut = is_cut.clone();
                files.at_each_step(move |step| {
                    if Some(step) == at {
                        is_cut.fetch_add(1, Ordering::AcqRel);
                        if is_silent {
                            end.give_up();
                            while !end.are_gone() {
                                thread::sleep(Duration::from_millis(1));
                            }
                        } else {
                            end.cut();
                        }
                    }
                    Ok(())
                });
            };
            let idle = |window: &mut Window| {
                window.until("not idle", |window| {
                    window.local.saving.is_none()
                        && (window.local.saves.is_empty() || window.away().is_some())
                });
            };
            ends(Some(*first), silent[0]);
            window.act(action);
            idle(&mut window);
            if is_cut.load(Ordering::Acquire) == 0 {
                window.close();
                break;
            }
            ends(Some(*second), silent[1]);
            idle(&mut window);
            let is_twice = is_cut.load(Ordering::Acquire) == 2;
            cuts += usize::from(is_twice);
            if is_twice {
                ends(None, false);
            }
            window.saved();
            runs += 1;
            let results = window.results();
            let last = results.last().map(|(_, result)| result.clone());
            let mine = fs::read(&notes).unwrap();
            let theirs = fs::read(&copy).ok();
            let has_text = match way {
                Way::SaveAs => theirs.as_deref() == Some(b"mine one\n"),
                _ => mine == b"mine one\n",
            };
            let is_old = match way {
                Way::SaveAs => theirs.is_none() && mine == b"one\n",
                _ => mine == b"one\n",
            };
            // Nobody knows after a silent end at one of these, so that has no end.
            let unknown = [Step::Arrived, Step::LookAgain, Step::Swap, Step::Confirm];
            let is_over = is_twice && silent == [true, true] && !unknown.contains(second);
            given_up += usize::from(is_over);
            let is_right = if is_over {
                last == Some(SaveResult::Failed) && is_old && window.local.tab.screen.modified
            } else {
                last == Some(SaveResult::Saved)
                    && has_text
                    && (way == Way::Save || mine == b"one\n")
                    && !window.local.tab.screen.modified
            };
            let left = setup.remote.names();
            let is_clean = left.iter().all(|name| !name.contains("ede"));
            if !is_right || !is_clean || results.len() != 1 || window.local.tab.uncertain.is_some()
            {
                bad.push(format!(
                    "{first:?}, {second:?} (twice {is_twice}): {left:?}, {results:?}, {:?}, {:?}",
                    window.local.tab.uncertain.is_some(),
                    window.message(),
                ));
            }
            window.close();
        }
    }
    eprintln!("{way:?} {silent:?}: {runs} runs, {cuts} with two ends, {given_up} given up");
    assert!(bad.is_empty(), "{way:?} {silent:?}:\n{}", bad.join("\n"));
}

#[test]
fn h2_a_save_silent_then_cut() {
    h2_silent(Way::Save, [true, false]);
}

#[test]
fn h2_a_save_cut_then_silent() {
    h2_silent(Way::Save, [false, true]);
}

#[test]
fn h2_a_save_silent_twice() {
    h2_silent(Way::Save, [true, true]);
}

#[test]
fn h2_a_save_as_silent_twice() {
    h2_silent(Way::SaveAs, [true, true]);
}

#[test]
fn h2_a_save_as_silent_then_cut() {
    h2_silent(Way::SaveAs, [true, false]);
}

/// F9: a save that ede has given up, after it had seen that the text did not arrive. The
/// user takes the edit back, or had made none before a Save As.
#[test]
fn f9_a_tab_after_a_save_that_was_given_up() {
    let mut bad = Vec::new();
    for (was_cut, is_save_as) in [(false, false), (true, false), (false, true), (true, true)] {
        let Some(setup) = Setup::new() else { return };
        let notes = setup.remote.write("notes.txt", b"one\n");
        let copy = setup.remote.path("copy.txt");
        let mut window = setup.window();
        window.open(&[&notes]);
        if !is_save_as {
            window.insert("mine ");
        }
        let hold = window.connections.hold(&web1());
        let connections = window.connections.clone();
        let ends = |at: Step| {
            let files = files_again(&connections, &hold);
            let end = files.clone();
            files.at_each_step(move |step| {
                if step == at {
                    end.give_up();
                    while !end.are_gone() {
                        thread::sleep(Duration::from_millis(1));
                    }
                }
                Ok(())
            });
        };
        let cut = |window: &mut Window| {
            window.until("not cut", |window| {
                window.away().is_some() && window.local.saving.is_none()
            });
        };
        ends(if was_cut { Step::Swap } else { Step::Room });
        window.act(Action::Save(is_save_as.then(|| copy.clone())));
        cut(&mut window);
        ends(Step::Room);
        cut(&mut window);
        let results = window.results();
        let message = window.message().to_owned();
        if !is_save_as {
            window.act(Action::Command(Command::Undo));
        }
        window.local.poll_background();
        let files = files_again(&connections, &hold);
        files.at_each_step(|_| Ok(()));
        window.until("not back", |window| window.away().is_none());
        let (text, is_modified) = (window.text(), window.local.tab.screen.modified);
        eprintln!(
            "was cut at the swap {was_cut}, Save As {is_save_as}: {results:?}, {message:?}, \
             text {text:?}, file {:?}, modified {is_modified}",
            fs::read_to_string(&notes).unwrap()
        );
        if is_modified {
            bad.push((was_cut, is_save_as));
        }
        window.close();
    }
    assert!(
        bad.is_empty(),
        "the text of the file, and still modified: {bad:?}"
    );
}

/// F4 in a whole window: an overwrite has arrived, and its answer got lost. Another window,
/// with a connection of its own, renames the folder before this one is back.
#[test]
fn f4_b_an_overwrite_that_arrived_before_a_rename() {
    let mut failed = Vec::new();
    for through in ["real", "link"] {
        let Some(setup) = Setup::new() else { return };
        fs::create_dir_all(setup.remote.path("real/old")).unwrap();
        std::os::unix::fs::symlink("real", setup.remote.path("link")).unwrap();
        let (from, to) = (
            setup.remote.path(through).join("old"),
            setup.remote.path(through).join("new"),
        );
        let notes = from.join("notes.txt");
        fs::write(&notes, "one\n").unwrap();
        let mut window = setup.window();
        window.open(&[&notes]);
        window.lose(&setup);
        window.insert("mine ");
        let tab = window.local.tab.screen.tab.unwrap();
        assert_eq!(window.keep_of(tab), Ok(()));
        window.close();
        setup.remote.server.come_back();
        fs::write(&notes, "theirs\n").unwrap();

        let mut window = setup.next_window();
        window.connect();
        window.results();
        window.act(Action::Save(None));
        window.saved();
        let results = window.results();
        let [(_, SaveResult::ChangedMeanwhile(conflict, _))] = &results[..] else {
            panic!("{results:?}");
        };
        cut_off(&mut window, &setup, Action::Overwrite(*conflict));
        assert_eq!(fs::read_to_string(&notes).unwrap(), "mine one\n");
        // As another window does it.
        fs::rename(&from, &to).unwrap();
        let change = crate::recovery::catalog::registry::Change::RetargetPaths {
            spellings: vec![(from.clone(), to.clone())],
            server: Some(web1()),
        };
        let profile = window.local.shared.as_ref().unwrap().profile();
        let renamed = profile.call(move |registry| transact(registry, change).map(drop));
        renamed.unwrap();
        let there = to.join("notes.txt");
        window.until("not renamed", |window| {
            window.local.tab.screen.path.as_deref() == Some(&*there)
        });
        window.come_back(&setup);
        window.saved();
        let results = window.results();
        eprintln!(
            "through {through}: {results:?}, {:?}, modified {}, file {:?}",
            window.message(),
            window.local.tab.screen.modified,
            fs::read_to_string(&there).unwrap()
        );
        if !matches!(results.last(), Some((_, SaveResult::Saved))) {
            failed.push(through);
            // What the user can do then.
            for _ in 0..2 {
                window.act(Action::Save(None));
                window.saved();
                eprintln!("  Save: {:?}", window.results());
                eprintln!("  {:?}", window.message());
            }
        }
        window.close();
    }
    assert!(
        failed.is_empty(),
        "a warning about the own text: {failed:?}"
    );
}

/// F4, what is said when the network ends once more while ede looks.
#[test]
fn f4_c_an_overwrite_that_arrived_did_not_happen() {
    let mut failed = Vec::new();
    for through in ["real", "link"] {
        let Some(setup) = Setup::new() else { return };
        fs::create_dir_all(setup.remote.path("real/old")).unwrap();
        std::os::unix::fs::symlink("real", setup.remote.path("link")).unwrap();
        let (from, to) = (
            setup.remote.path(through).join("old"),
            setup.remote.path(through).join("new"),
        );
        let notes = from.join("notes.txt");
        fs::write(&notes, "one\n").unwrap();
        let mut window = setup.window();
        window.open(&[&notes]);
        window.lose(&setup);
        window.insert("mine ");
        let tab = window.local.tab.screen.tab.unwrap();
        assert_eq!(window.keep_of(tab), Ok(()));
        window.close();
        setup.remote.server.come_back();
        fs::write(&notes, "theirs\n").unwrap();

        let mut window = setup.next_window();
        window.connect();
        window.results();
        window.act(Action::Save(None));
        window.saved();
        let results = window.results();
        let [(_, SaveResult::ChangedMeanwhile(conflict, _))] = &results[..] else {
            panic!("{results:?}");
        };
        cut_off(&mut window, &setup, Action::Overwrite(*conflict));
        assert_eq!(fs::read_to_string(&notes).unwrap(), "mine one\n");
        // As another window does it.
        fs::rename(&from, &to).unwrap();
        let change = crate::recovery::catalog::registry::Change::RetargetPaths {
            spellings: vec![(from.clone(), to.clone())],
            server: Some(web1()),
        };
        let profile = window.local.shared.as_ref().unwrap().profile();
        let renamed = profile.call(move |registry| transact(registry, change).map(drop));
        renamed.unwrap();
        let there = to.join("notes.txt");
        window.until("not renamed", |window| {
            window.local.tab.screen.path.as_deref() == Some(&*there)
        });
        let hold = window.connections.hold(&web1());
        let connections = window.connections.clone();
        setup.remote.server.come_back();
        let files = files_again(&connections, &hold);
        let end = files.clone();
        files.at_each_step(move |step| {
            if step == Step::Look {
                end.cut();
            }
            Ok(())
        });
        window.saved();
        let results = window.results();
        eprintln!(
            "through {through}: {results:?}, {:?}, modified {}, file {:?}",
            window.message(),
            window.local.tab.screen.modified,
            fs::read_to_string(&there).unwrap()
        );
        if window.message().contains("did not happen") {
            failed.push(through);
        }
        window.close();
    }
    assert!(failed.is_empty(), "it has happened: {failed:?}");
}

/// F5 in a whole window: a file that is reached through a link gets another name in the
/// folder panel and is saved at once. The connection ends at the swap, and the link leads
/// to another folder when it is back.
#[test]
fn f5_b_a_link_that_moved_after_a_rename_in_ede() {
    let mut wrong = Vec::new();
    for is_renamed in [false, true] {
        let Some(setup) = Setup::new() else { return };
        let (site, mut window) = setup.site();
        fs::create_dir(site.join("a")).unwrap();
        fs::create_dir(site.join("b")).unwrap();
        let link = site.join("link");
        std::os::unix::fs::symlink("a", &link).unwrap();
        let first = if is_renamed { "old" } else { "file" };
        fs::write(site.join("a").join(first), "one\n").unwrap();
        fs::write(site.join("b/file"), "mine one\n").unwrap();
        window.open(&[&link.join(first)]);
        if is_renamed {
            let answer = window.entry(super::entries::rename(link.join("old"), "file"));
            assert_eq!(answer, Ok(link.join("file")));
        }
        window.insert("mine ");
        cut_off_at(&mut window, &setup, Step::Swap, Action::Save(None));
        window.results();
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink("b", &link).unwrap();
        window.come_back(&setup);
        window.saved();
        let results = window.results();
        let text = fs::read_to_string(site.join("a/file")).unwrap();
        eprintln!(
            "renamed {is_renamed}: {results:?}, {:?}, modified {}, a/file {text:?}",
            window.message(),
            window.local.tab.screen.modified
        );
        if matches!(results.last(), Some((_, SaveResult::Saved))) && text != "mine one\n" {
            wrong.push(is_renamed);
        }
        window.close();
    }
    assert!(
        wrong.is_empty(),
        "Saved, and the file has the old text: {wrong:?}"
    );
}
