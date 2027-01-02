//! Backups at moments that seldom come: beside a save, a paste, a disk that is slow or
//! full, and what the user does to restored edits.

use super::*;

/// A window with an edited `a.txt` that is backed up, and that compares again after an
/// hour or when it is told to.
fn seldom(place: &Place, edited_before: bool) -> Window {
    if edited_before {
        place.edited("a.txt").kill();
    } else {
        place.write("a.txt", "file\n");
    }
    let startup = Startup {
        paths: vec!["a.txt".into()],
        ..Startup::default()
    };
    let mut window = place.start_at(Duration::from_secs(3600), startup);
    window.show("a.txt");
    if !edited_before {
        window.act(Action::Insert("my ".into()));
    }
    window.back_up();
    assert_eq!(window.text("a.txt"), "my file\n");
    window
}

impl Window {
    /// All sessions of the profile.
    pub(super) fn sessions(&self) -> Vec<Id> {
        let shared = self.local.shared.as_ref().unwrap();
        let page = shared.profile().call(|registry| registry.page(None));
        page.unwrap().iter().map(|session| session.id).collect()
    }
}

/// C6: a save ends the backup right away. What another program writes after it is no
/// reason to bring the saved text back.
#[test]
fn a_change_right_after_a_save_brings_nothing_back() {
    for edited_before in [false, true] {
        let place = Place::new();
        let mut window = seldom(&place, edited_before);
        window.act(Action::Insert("own ".into()));
        assert_eq!(window.save(), SaveResult::Saved);
        window.until("not ended", |window| window.local.backups.is_settled());
        place.write("a.txt", "formatted\n");
        window.kill();
        assert_eq!(place.after_start("a.txt"), saved("formatted\n"));
        place.is_clean();
    }
}

/// C6: Save As, and a crash at any step of it, before the backup knows what was typed
/// last. The edits are in one of the two files or come back, and ede does not take its
/// own text for a change by somebody else.
#[test]
fn a_crash_during_save_as_is_no_change_by_others() {
    use IoPoint::*;
    for edited_before in [false, true] {
        for point in [Some(Publish), Some(DirectorySync), Some(Verify), None] {
            for typed in [false, true] {
                let what = format!("{edited_before} {point:?} {typed}");
                let place = Place::new();
                let mut window = seldom(&place, edited_before);
                window.act(Action::Insert("own ".into()));
                if let Some(point) = point {
                    window.files.hold(point);
                }
                window.inbox.try_iter().for_each(drop);
                window.act(Action::Save(Some(place.path("b.txt"))));
                match point {
                    Some(_) => window.until(&what, |window| window.files.is_held()),
                    None => assert_eq!(window.saved(), SaveResult::Saved, "{what}"),
                }
                if typed {
                    window.act(Action::Insert("more ".into()));
                    window.back_up();
                }
                window.kill();

                let is_there = place.path("b.txt").exists();
                assert_eq!(is_there, point != Some(Publish), "{what}");
                let window = place.start(&["a.txt", "b.txt"]);
                let told = window.notices.join("\n") + window.message();
                assert!(!told.contains("meanwhile"), "{what}: {told}");
                window.kill();
                assert_eq!(place.read("a.txt"), "file\n", "{what}");
                let text = if typed {
                    "my own more file\n"
                } else {
                    "my own file\n"
                };
                // The tab has its new name with the last step.
                let of_which = if point.is_none() { "b.txt" } else { "a.txt" };
                let expected = match (of_which, typed) {
                    ("b.txt", false) => saved(text),
                    _ => unsaved(text),
                };
                assert_eq!(place.after_start(of_which), expected, "{what}");
            }
        }
    }
}

/// C6: the same when the tab has its new file already and the backup does not know that
/// yet. ede knows its own text in it, also in a folder that a link leads to, as `/tmp`
/// is on macOS. A file with another text is what the user wants to see.
#[test]
fn a_crash_right_after_save_as_is_no_change_by_others() {
    let cases = [false, true].map(|edited| ["b.txt", "link/b.txt"].map(|name| (edited, name)));
    for (edited_before, name) in cases.into_iter().flatten() {
        for is_changed in [false, true] {
            let what = format!("{edited_before} {name} {is_changed}");
            let place = Place::new();
            fs::create_dir(place.path("folder")).unwrap();
            std::os::unix::fs::symlink("folder", place.path("link")).unwrap();
            let mut window = seldom(&place, edited_before);
            window.act(Action::Insert("own ".into()));
            window.files.hold(IoPoint::Verify);
            window.inbox.try_iter().for_each(drop);
            window.act(Action::Save(Some(place.path(name))));
            window.until("no save", |window| window.files.is_held());
            window.act(Action::Insert("more ".into()));
            window.back_up();
            window.profile.fail(IoPoint::BackupWrite);
            window.files.release();
            assert_eq!(window.saved(), SaveResult::Saved, "{what}");
            assert_eq!(window.labels(), ["b.txt"], "{what}");
            window.kill();
            assert_eq!(place.read(name), "my own file\n", "{what}");
            if is_changed {
                place.write(name, "other\n");
                let mut window = place.start(&[name]);
                assert_eq!(window.text("b.txt"), "other\n", "{what}");
                let session = window.with_kept(name);
                window.act(Action::SelectSession(session));
                assert_eq!(window.text("b.txt"), "my own more file\n", "{what}");
                let told = window.message();
                let is_safe = told.ends_with("so Save will not write over it.");
                assert!(is_safe, "{what}: {told}");
                continue;
            }
            let mut window = place.start(&[name]);
            assert_eq!(window.text("b.txt"), "my own more file\n", "{what}");
            let told = "Restored your unsaved edits to b.txt";
            assert_eq!(window.message(), told, "{what}");
            assert_eq!(window.save(), SaveResult::Saved, "{what}");
            assert_eq!(place.read(name), "my own more file\n", "{what}");
        }
    }
}

/// C2: two paths to one file are two files for ede. A start with the other path shows
/// the file as it is, and says where the edits are.
#[test]
fn a_start_with_another_path_to_the_file_tells_of_its_edits() {
    let place = Place::new();
    fs::create_dir(place.path("folder")).unwrap();
    std::os::unix::fs::symlink("folder", place.path("link")).unwrap();
    place.edited("folder/a.txt").kill();
    let mut window = place.start(&["link/a.txt"]);
    assert_eq!(window.text("a.txt"), "file\n");
    let told = window.notices.join("\n") + window.message();
    let there = "Restored your unsaved edits to a.txt in the session ";
    assert!(told.contains(there), "{told}");
    window.act(Action::SelectSession(window.with_kept("folder/a.txt")));
    assert_eq!(window.text("a.txt"), "my file\n");
}

/// C6: a save writes other text while Undo leads back to the restored edits. That these
/// are on the row does not say what is in the file.
#[test]
fn the_text_of_a_save_counts_beside_restored_edits() {
    for point in [IoPoint::Publish, IoPoint::DirectorySync] {
        let place = Place::new();
        let mut window = place.edited_again("a.txt");
        window.back_up();
        window.act(Action::Insert("new ".into()));
        window.files.hold(point);
        window.act(Action::Save(None));
        window.until("no save", |window| window.files.is_held());
        window.command(Command::Undo);
        window.back_up();
        window.kill();
        let mut window = place.start(&["a.txt"]);
        assert_eq!(window.text("a.txt"), "my file\n");
        assert_eq!(window.message(), "Restored your unsaved edits to a.txt");
        assert_eq!(window.save(), SaveResult::Saved, "{}", window.message());
    }
}

/// The edits that came back are one step of Undo, and nobody noted where the caret was
/// then. Undo can go past them and Redo come back: the caret is in the text each time,
/// and where the edit was that Redo did.
#[test]
fn undo_goes_past_edits_that_came_back() {
    let cases = [
        ("one\n", "typed before the crash", "X"),
        ("", "typed before the crash", "X"),
        ("one\n", "ä漢 text", "ü"),
        ("one\ntwo\n", "x", "ä漢"),
    ];
    for (base, typed, more) in cases {
        let place = Place::new();
        place.write("a.txt", base);
        let mut window = place.start(&["a.txt"]);
        window.command(Command::Move(Movement::Finish, false));
        window.act(Action::Insert(typed.into()));
        window.back_up();
        window.kill();

        let mut window = place.start(&["a.txt"]);
        let back = format!("{base}{typed}");
        assert_eq!(window.text("a.txt"), back);
        window.command(Command::Move(Movement::Finish, false));
        window.act(Action::Insert(more.into()));
        let all = format!("{back}{more}");
        for _ in 0..2 {
            for text in [&back, base] {
                window.command(Command::Undo);
                assert_eq!(window.text("a.txt"), text);
            }
            for text in [&back, &all] {
                window.command(Command::Redo);
                assert_eq!(&window.text("a.txt"), text);
                // The view was made, so the window can be used.
                assert!(window.local.tab.screen.view.is_some(), "{text:?}");
            }
        }
        // Typing goes on after the last edit.
        window.act(Action::Insert("!".into()));
        assert_eq!(window.text("a.txt"), format!("{all}!"));
        // With the restored edits undone, what is typed next is a step of its own.
        for _ in 0..3 {
            window.command(Command::Undo);
        }
        window.command(Command::Move(Movement::Start, false));
        window.act(Action::Insert("new ".into()));
        window.command(Command::Undo);
        window.command(Command::Redo);
        assert_eq!(window.text("a.txt"), format!("new {base}"));
        assert_eq!(window.local.tab.screen.position.caret, 4);
    }
}

/// C7: the user undoes restored edits and types something else. After a crash there
/// are both: nobody has saved or discarded the old ones.
#[test]
fn undone_edits_stay_beside_what_was_typed_then() {
    for redone in [false, true] {
        let place = Place::new();
        let mut window = place.edited_again("a.txt");
        window.command(Command::Undo);
        if redone {
            window.command(Command::Redo);
        }
        window.act(Action::Insert("x ".into()));
        window.back_up();
        window.kill();
        let mut window = place.start(&[]);
        let mut texts = Vec::new();
        for session in window.sessions() {
            window.act(Action::SelectSession(session));
            window.settle();
            if window.labels().iter().any(|label| label == "a.txt") {
                texts.push(window.text("a.txt"));
            }
        }
        texts.sort();
        let expected: &[&str] = match redone {
            false => &["filx e\n", "my file\n"],
            true => &["my x file\n"],
        };
        assert_eq!(texts, expected);
        window.kill();
    }

    // To save what was typed then ends both.
    let place = Place::new();
    let mut window = place.edited_again("a.txt");
    window.command(Command::Undo);
    window.act(Action::Insert("x ".into()));
    window.back_up();
    assert_eq!(window.save(), SaveResult::Saved);
    window.act(Action::Insert("y ".into()));
    window.back_up();
    window.until("the row has them", |window| {
        window.local.kept_on_row(window.tab("a.txt")).is_none()
    });
    window.kill();
    assert_eq!(place.after_start("a.txt"), unsaved("filx y e\n"));
}

/// C8: Quit while tabs still wait for their turn in the backup.
#[test]
fn quit_does_not_wait_for_backups_that_nobody_needs() {
    let place = Place::new();
    let names: Vec<_> = (0..2 * ROUND)
        .map(|number| format!("{number}.txt"))
        .collect();
    for name in &names {
        place.write(name, "word\n");
    }
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    let startup = Startup {
        paths: names.iter().map(PathBuf::from).collect(),
        ..Startup::default()
    };
    let mut window = place.start_at(Duration::from_secs(3600), startup);
    for operation in [Operation::First, Operation::ReplaceAll] {
        window.act(replace_all("word", "text", operation));
        window.until("nothing replaced", |window| !window.local.search.busy());
    }
    // The first of them wait for a slow disk.
    window.profile.hold(IoPoint::BackupFiles);
    window.local.backups.hurry();
    window.step();
    window.until("no round", |window| window.profile.is_held());
    let answers: Vec<_> = names.iter().map(|name| (*name, Discard)).collect();
    assert_eq!(window.quit_with(&answers), None);
    window.profile.release();
    // Otherwise the end waits for them.
    assert_eq!(window.local.backups.queue.len(), 0);
    assert_eq!(window.local.backups.notes.len(), 0);
    window.local.last_backup();
    window.local.close();
    assert_eq!(place.left(), (0, 0));
}

/// C16: only what is unsaved is worth a message. That the list can not say that a tab
/// was saved is none.
#[test]
fn a_saved_tab_does_not_say_that_it_is_not_backed_up() {
    let place = Place::new();
    let mut window = place.edited("a.txt");
    window.profile.fail(IoPoint::BackupWrite);
    assert_eq!(window.save(), SaveResult::Saved);
    for _ in 0..200 {
        window.step();
    }
    assert_eq!(window.message(), "Saved");
    let tab = window.local.tabs.with_id(window.tab("a.txt")).unwrap();
    assert_eq!(window.local.backup_warning(tab), None);
    // It is said once that is possible.
    window.profile.fail(None);
    window.back_up();
    place.write("a.txt", "formatted\n");
    window.kill();
    assert_eq!(place.after_start("a.txt"), saved("formatted\n"));
}

/// C16: a backup that failed is tried again after the interval, also when the kept
/// edits on the row wait for it.
#[test]
fn a_failing_backup_waits_for_its_time() {
    let place = Place::new();
    let mut window = seldom(&place, true);
    window.may_fail = true;
    window.profile.fail(IoPoint::BackupWrite);
    window.files.hold(IoPoint::Publish);
    window.act(Action::Save(None));
    window.until("no save", |window| window.files.is_held());
    window.act(Action::Insert("more ".into()));
    window.files.release();
    window.saved();
    window.profile.set(|state| state.done.clear());
    let end = Instant::now() + Duration::from_millis(300);
    while Instant::now() < end {
        window.step();
    }
    let done = window.profile.state.lock().unwrap().done.clone();
    assert!(!done.contains(&IoPoint::BackupWrite), "{done:?}");
}

/// C18: a shorter interval counts from the moment when it is set.
#[test]
fn a_shorter_interval_is_heard() {
    let place = Place::new();
    let mut window = seldom(&place, false);
    window.act(Action::Insert("own ".into()));
    window.local.set_shared_interval(INTERVAL);
    let row = window.local.file_row(window.tab("a.txt")).unwrap();
    let before = window.local.backups.rows[&row].number;
    window.until("not backed up", |window| {
        let backed = &window.local.backups.rows[&row];
        backed.number != before && backed.is_there
    });
    window.kill();
    assert_eq!(place.after_start("a.txt"), unsaved("my own file\n"));
}

/// C12: a paste that is on its way into a tab goes into the text that the user sees.
/// The edits of another window come after it.
#[test]
fn a_tab_that_receives_a_paste_is_not_loaded_again() {
    let place = Place::new();
    let first = place.edited("a.txt");
    let mut second = first.beside(&place, "a.txt");
    let tab = second.tab("a.txt");
    *second.local.view_cancel.receiving.lock().unwrap() = Some(tab);
    first.kill();
    second.wait();
    assert_eq!(second.text("a.txt"), "file\n");
    *second.local.view_cancel.receiving.lock().unwrap() = None;
    second.until("not restored", |window| {
        window.message().starts_with("Restored")
    });
    assert_eq!(second.text("a.txt"), "my file\n");
}

/// C14: a tab with restored edits follows its row also while its session is not on
/// screen. Otherwise Quit would ask about edits that another window has discarded, and
/// Save would write them.
#[test]
fn a_tab_that_is_not_on_screen_follows_its_row() {
    for what in ["quit", "close", "save"] {
        let place = Place::new();
        place.write("b.txt", "other\n");
        let mut first = place.edited_again("a.txt");
        let mut second = first.beside(&place, "a.txt");
        let session = second.local.session_scope().unwrap();
        second.back_up();
        assert_eq!(second.text("a.txt"), "my file\n");
        second.act(Action::NewSession("Elsewhere".into()));
        second.local.open_and_switch(&place.path("b.txt")).unwrap();
        second.settle();

        match what {
            "quit" => first.quit(&[("a.txt", Discard)]),
            "close" => first.close("a.txt", Discard).unwrap(),
            _ => assert_eq!(first.save(), SaveResult::Saved),
        }
        let there = |window: &Window| {
            let mut tabs = window.local.tabs.iter();
            let tab = tabs.find(|tab| tab.scope == Some(session))?;
            Some(window.local.state_of(tab).unwrap().screen.modified)
        };
        let expected = (what != "close").then_some(false);
        second.until(what, |window| there(window) == expected);
        assert_eq!(second.quit_with(&[]), None, "{what}");
        let text = if what == "save" {
            "my file\n"
        } else {
            "file\n"
        };
        assert_eq!(place.read("a.txt"), text, "{what}");
    }
}

/// C24: a start names a file and goes on in the session of before the crash. It says
/// nothing about the other files there, which nobody has asked for.
#[test]
fn a_start_checks_only_the_files_that_it_names() {
    let place = Place::new();
    for name in ["a.txt", "b.txt", "c.txt"] {
        place.write(name, "file\n");
    }
    let mut window = place.start(&["a.txt", "b.txt", "c.txt"]);
    window.edit("a.txt", "my ");
    window.back_up();
    window.kill();
    for name in ["b.txt", "c.txt"] {
        fs::remove_file(place.path(name)).unwrap();
    }

    for (names, count) in [(&["a.txt"][..], 0), (&["a.txt", "c.txt"], 1)] {
        let mut window = place.start(names);
        assert_eq!(window.labels(), ["a.txt", "b.txt", "c.txt"], "{names:?}");
        assert_eq!(window.text("a.txt"), "my file\n");
        assert_eq!(window.alerts.len(), count, "{names:?}: {:?}", window.alerts);
        // The others are loaded when the user looks at them.
        let rests = |name| window.local.state(window.tab(name)).unwrap().rest;
        assert_eq!(rests("b.txt"), Rest::NotLoaded);
        window.kill();
    }
}

/// C24: every file that a start names is looked for, whatever session it shows.
#[test]
fn a_start_tells_about_edits_to_each_named_file() {
    let place = Place::new();
    for name in ["b.txt", "c.txt"] {
        place.write(name, "other\n");
    }
    place.edited("a.txt").kill();
    // This start tells that they are back.
    place.start(&[]).kill();

    let window = place.start(&["b.txt", "a.txt"]);
    let told = "Unsaved edits to a.txt are in the session Session 1";
    assert_eq!(window.notices, [told]);
    assert_eq!(window.labels(), ["b.txt", "a.txt"]);
    window.kill();

    let mut window = place.start(&["c.txt"]);
    window.edit("c.txt", "my ");
    window.back_up();
    window.kill();
    place.start(&[]).kill();
    let window = place.start(&["b.txt", "a.txt", "c.txt"]);
    let [told] = &window.notices[..] else {
        panic!("{:?}", window.notices);
    };
    let start = "Unsaved edits to a.txt, c.txt are in the sessions Session ";
    assert!(told.starts_with(start), "{told}");
    window.kill();

    // The first one has the session. What is said of the other one stays true.
    let mut window = place.start(&["c.txt", "a.txt"]);
    assert_eq!(window.text("c.txt"), "my other\n");
    let told = "Unsaved edits to a.txt are in the session Session 1";
    assert_eq!(window.notices, [told]);
    window.kill();
}

/// C13: the message counts tabs when it can not count files.
#[test]
fn edits_to_one_file_are_not_called_two_files() {
    let place = Place::new();
    let mut first = place.edited("a.txt");
    first.act(Action::NewSession("Other".into()));
    first.local.open_and_switch(&place.path("a.txt")).unwrap();
    first.edit("a.txt", "her ");
    first.back_up();
    first.kill();
    let window = place.start(&["a.txt"]);
    let told = window.notices.join("\n") + window.message();
    assert!(told.contains(" and those in 1 other tab"), "{told}");
    window.kill();
}

/// C7: edits were undone here, and another window has closed their tab since. They do
/// not come back into a tab of their own.
#[test]
fn undone_edits_stay_away_when_another_window_closes_their_tab() {
    let place = Place::new();
    let mut window = seldom(&place, false);
    window.command(Command::Undo);
    assert!(!window.is_modified("a.txt"));
    let mut other = window.beside(&place, "a.txt");
    // It may once this window has no unsaved edits for everyone to see.
    window.until("refused", |_| other.close("a.txt", Discard).is_ok());
    other.quit(&[]);
    window.until("not closed", |window| window.labels().is_empty());
    window.back_up();
    window.kill();
    let window = place.start(&[]);
    assert_eq!(window.notices, [""; 0]);
    let sought = Sought::Files(None, vec![place.path("a.txt")]);
    let look = move |registry: &mut Registry| registry.with_edits(&sought);
    let found = window.local.shared.as_ref().unwrap().profile().call(look);
    assert!(found.unwrap().is_empty());
}

/// C4: a tab stays open because it could not be closed. Its edits are backed up again
/// at once, as the backup had been given up for that.
#[test]
fn edits_of_a_refused_close_are_backed_up_at_once() {
    for closes_session in [false, true] {
        let place = Place::new();
        let mut window = seldom(&place, false);
        window.profile.fail(IoPoint::JournalWrite);
        window.may_fail = true;
        if closes_session {
            let session = window.local.session_scope().unwrap();
            let said = window.close_session(session, &[("a.txt", Discard)]);
            assert!(!matches!(said, Said::Closed(_)), "{said:?}");
        } else {
            let said = window.close("a.txt", Discard).unwrap_err();
            assert!(matches!(said, Said::Fails(_)), "{said:?}");
        }
        window.profile.fail(None);
        let tab = window.tab("a.txt");
        window.until("no backup", |window| {
            window.local.backup_of(tab).unwrap().is_some()
        });
        window.kill();
        assert_eq!(place.after_start("a.txt"), unsaved("my file\n"));
    }
}

/// A save takes edits that came back after a crash off their row. A look at the list
/// that began before that still has them there. The tab is not opened anew for them: it
/// would lose its undo history.
#[test]
fn an_older_look_at_the_list_does_not_bring_saved_edits_back() {
    let place = Place::new();
    place.write("a.txt", "file\n");
    let mut window = place.start(&["a.txt"]);
    window.edit("a.txt", "my ");
    window.back_up();
    window.kill();
    let mut window = place.start(&["a.txt"]);
    assert_eq!(window.text("a.txt"), "my file\n");
    window.act(Action::Insert("more ".into()));

    window.local.hold_look();
    assert_eq!(window.save(), SaveResult::Saved);
    window.until("the edits stay", |window| {
        window.local.ending_kept.is_empty()
    });
    window.local.release_look();
    for _ in 0..50 {
        window.step();
    }
    window.settle();
    assert_eq!(contents(&mut window.local), "my more file\n");
    window.command(Command::Undo);
    assert_eq!(contents(&mut window.local), "my file\n");
}

/// C6: what the user types while a save runs stays backed up when that save ends.
#[test]
fn typing_beside_a_save_is_backed_up() {
    let place = Place::new();
    let mut window = seldom(&place, false);
    window.files.hold(IoPoint::Verify);
    window.inbox.try_iter().for_each(drop);
    window.act(Action::Save(None));
    window.until("no save", |window| window.files.is_held());
    window.act(Action::Insert("more ".into()));
    window.back_up();
    window.files.release();
    assert_eq!(window.saved(), SaveResult::Saved);
    window.until("not settled", |window| window.local.backups.is_settled());
    window.kill();
    assert_eq!(place.after_start("a.txt"), unsaved("my more file\n"));
}

/// The same in a tab without a file name while its Save As runs: the profile has the
/// text at any time, and right after the save the backup of the new file has it.
#[test]
fn typing_beside_the_save_as_of_an_untitled_tab_is_backed_up() {
    let untitled = |interval: Duration, point: IoPoint| {
        let place = Place::new();
        let mut window = place.start_at(interval, Startup::default());
        window.act(Action::New);
        window.settle();
        window.act(Action::Insert("note ".into()));
        window.files.hold(point);
        window.inbox.try_iter().for_each(drop);
        window.act(Action::Save(Some(place.path("b.txt"))));
        window.until("no save", |window| window.files.is_held());
        window.act(Action::Insert("more ".into()));
        (place, window)
    };
    for point in [IoPoint::Publish, IoPoint::Verify] {
        let (place, mut window) = untitled(INTERVAL, point);
        let tab = window.local.tab.screen.tab.unwrap();
        window.until("not stored", |window| window.local.is_stored(tab));
        window.kill();
        let mut window = place.start(&[]);
        let label = window.labels().pop().unwrap();
        assert_eq!(window.text(&label), "note more ", "{point:?}");
        assert_eq!(place.path("b.txt").exists(), point == IoPoint::Verify);
        window.kill();
    }

    let (place, mut window) = untitled(Duration::from_secs(3600), IoPoint::Verify);
    window.files.release();
    assert_eq!(window.saved(), SaveResult::Saved);
    let tab = window.tab("b.txt");
    window.until("no backup", |window| {
        window.local.backup_of(tab).unwrap().is_some()
    });
    window.kill();
    assert_eq!(place.after_start("b.txt"), unsaved("note more "));
}

/// C24: what became of the other files of a session is told when the user looks at them,
/// also when a start names its folder.
#[test]
fn a_start_with_a_folder_says_nothing_about_other_files() {
    let place = Place::new();
    let names = ["a.txt", "b.txt", "c.txt"];
    let folder = || Startup {
        folder: Some(place.path("")),
        ..Startup::default()
    };
    let mut window = {
        names.iter().for_each(|name| place.write(name, "file\n"));
        place.start_with(folder())
    };
    for name in names {
        window.local.open_and_switch(&place.path(name)).unwrap();
        window.settle();
    }
    window.edit("a.txt", "my ");
    window.back_up();
    window.kill();
    fs::remove_file(place.path("b.txt")).unwrap();
    fs::remove_file(place.path("c.txt")).unwrap();
    let mut window = place.start_with(folder());
    assert_eq!(window.text("a.txt"), "my file\n");
    for _ in 0..50 {
        window.step();
    }
    assert_eq!(window.alerts, [""; 0]);
    window.kill();
}

/// C24: edits that an earlier start has told of are named again beside newer ones in the
/// same session.
#[test]
fn a_start_names_older_edits_beside_newer_ones() {
    let place = Place::new();
    for name in ["a.txt", "b.txt", "c.txt"] {
        place.write(name, "file\n");
    }
    let mut window = place.start(&["a.txt", "b.txt"]);
    window.edit("b.txt", "my ");
    window.back_up();
    window.kill();
    let mut window = place.start(&["b.txt"]);
    window.edit("a.txt", "new ");
    window.back_up();
    window.kill();
    let mut window = place.start(&["c.txt", "b.txt", "a.txt"]);
    let told = "Restored your unsaved edits to a.txt in the session Session 1. \
                Unsaved edits to b.txt are in the session Session 1.";
    window.until("not told", |window| {
        window.message() == told || window.notices.iter().any(|notice| notice == told)
    });
    window.kill();
}

/// Everything that the user has named belongs to a start: when it can not be opened,
/// another one is shown. The other files of a session that is shown again do not.
#[test]
fn a_start_is_about_what_the_user_has_named() {
    let place = Place::new();
    let mut window = place.edited("a.txt");
    place.write("b.txt", "other\n");
    window.local.open_and_switch(&place.path("b.txt")).unwrap();
    window.settle();
    window.kill();
    let started = |startup: Startup| {
        let mut window = place.start_with(startup);
        // The first tab that is there ends the start.
        window.local.start(place.path(""), vec!["a.txt".into()]);
        let tabs = window.local.tabs.iter();
        let mut named: Vec<_> = tabs
            .filter(|tab| tab.startup)
            .map(|tab| tab.label.to_string())
            .collect();
        named.sort();
        window.kill();
        named
    };
    let path = || vec![PathBuf::from("a.txt")];
    let again = Startup {
        paths: path(),
        ..Startup::default()
    };
    assert_eq!(started(again), ["a.txt"]);
    let (input, _writer) = std::os::unix::net::UnixStream::pair().unwrap();
    let beside_input = Startup {
        paths: path(),
        source: Some(crate::stream::Source::Stdin(fs::File::from(
            std::os::fd::OwnedFd::from(input),
        ))),
        ..Startup::default()
    };
    assert_eq!(started(beside_input), ["Stdin", "a.txt"]);
}

/// After a crash the folder of a session is gone, as that of a disk that is not mounted.
/// The session is shown nevertheless when it has edits, since nothing else leads to
/// them, and Save As stores them elsewhere. Without edits it stays shut.
#[test]
fn a_session_with_edits_is_shown_without_its_folder() {
    let place = Place::new();
    let mut window = place.start(&[]);
    for folder in ["empty", "project"] {
        fs::create_dir(place.path(folder)).unwrap();
        window.act(Action::OpenFolder(place.path(folder)));
    }
    place.write("project/a.txt", "file\n");
    let path = place.path("project/a.txt");
    window.local.open_and_switch(&path).unwrap();
    window.settle();
    window.edit("a.txt", "my ");
    window.back_up();
    window.kill();

    for folder in ["empty", "project"] {
        fs::remove_dir_all(place.path(folder)).unwrap();
    }
    let mut window = place.start(&[]);
    let (empty, project) = (window.session("empty"), window.session("project"));
    let refused = window.local.action(Action::SelectSession(empty));
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("Folder not found"), "{refused}");
    window.act(Action::SelectSession(project));
    window.settle();
    assert_eq!(window.text("a.txt"), "my file\n");
    window.act(Action::Save(Some(place.path("b.txt"))));
    window.until("not saved", |window| window.labels() == ["b.txt"]);
    assert_eq!(place.read("b.txt"), "my file\n");
    window.kill();
}
