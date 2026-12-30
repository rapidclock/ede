//! Tabs that sleep and whose undo history is lost. The backup does not need that, so
//! their edits come back from there.

use super::*;
use crate::{document::NEWER_EDITS_LOST, editor::session::Rest};

/// Enough for some of them to fall asleep.
const TABS: usize = 20;

fn names() -> Vec<String> {
    (0..TABS).map(|number| format!("{number}.txt")).collect()
}

/// A window with all of these files, that compares after an hour or when it is told to.
fn seldom(place: &Place) -> Window {
    let startup = Startup {
        paths: names().iter().map(PathBuf::from).collect(),
        ..Startup::default()
    };
    place.start_at(Duration::from_secs(3600), startup)
}

/// The same with `text` in place of `word`, which is in the files.
fn changed(place: &Place) -> Window {
    for name in names() {
        place.write(&name, "word\n");
    }
    let mut window = seldom(place);
    window.replace("word", "text");
    window
}

/// The same after a crash.
fn restored(place: &Place) -> Window {
    let mut window = changed(place);
    window.back_up();
    window.kill();
    let mut window = seldom(place);
    for name in names() {
        assert_eq!(window.text(&name), "text\n");
    }
    window
}

impl Window {
    fn replace(&mut self, from: &str, to: &str) {
        for operation in [Operation::First, Operation::ReplaceAll] {
            self.act(replace_all(from, to, operation));
            self.until("nothing replaced", |window| !window.local.search.busy());
        }
    }

    /// What sleeps loses the edits after its last backup. One of these tabs.
    fn lose_newest(&mut self) -> String {
        self.back_up();
        for name in names() {
            self.show(&name);
            let document = self.local.tab.screen.document.unwrap();
            let compact = Request::Compact(document);
            self.local.call_background(compact).unwrap();
            self.act(Action::Insert("newest ".into()));
        }
        self.lose(&["history", "text"])
    }

    /// What sleeps loses its undo history. The name of one of these tabs.
    fn lose_histories(&mut self) -> String {
        self.lose(&["history"])
    }

    /// The same with these working files.
    fn lose(&mut self, files: &[&str]) -> String {
        let asleep = |window: &Self| {
            let is_asleep = |name: &String| {
                let tab = window.tab(name);
                window.local.state(tab).unwrap().rest == Rest::Asleep
            };
            names().into_iter().rfind(is_asleep)
        };
        self.until("nobody sleeps", |window| asleep(window).is_some());
        let name = asleep(self).unwrap();
        let work = self.local.shared.as_ref().unwrap().work().to_owned();
        for folder in fs::read_dir(work).unwrap() {
            let folder = folder.unwrap().path();
            // Only what sleeps has that.
            if folder.join("view").exists() {
                for file in files {
                    // The same file can have a name in the folder of before.
                    fs::remove_file(folder.join(file)).unwrap();
                    fs::write(folder.join(file), "").unwrap();
                }
            }
        }
        name
    }
}

/// C10: nobody saves the older edits in place of the newest ones without having been told.
#[test]
fn older_edits_are_not_saved_unasked() {
    let is = |place: &Place, name: &str, text: &str| place.read(name) == text;
    // A search can have met the tab before, or the user has seen it.
    for first in ["", "search", "show"] {
        let place = Place::new();
        let mut window = changed(&place);
        let name = window.lose_newest();
        let tab = window.tab(&name);
        match first {
            "search" => {
                window.replace("newest", "last");
                assert_ne!(window.local.tab.screen.tab, Some(tab));
                assert!(window.local.state(tab).unwrap().screen.document.is_some());
            }
            "show" => {
                window.show(&name);
                window.show("0.txt");
                assert_ne!(window.local.tab.screen.tab, Some(tab));
            }
            _ => {}
        }
        let after = After::QuitTab(tab);
        let save = |window: &mut Window| window.local.action(Action::SaveGuard(after, None));
        if first != "show" {
            let error = save(&mut window).unwrap_err();
            assert!(error.to_string().ends_with(NEWER_EDITS_LOST), "{error}");
            assert!(is(&place, &name, "word\n"));
        }
        window.until("not opened again", |window| !window.local.settling(tab));
        save(&mut window).unwrap();
        window.until("not saved", |_| is(&place, &name, "text\n"));
    }

    let place = Place::new();
    let mut window = changed(&place);
    window.lose_newest();
    let run = |window: &mut Window| {
        window.act(Action::SaveAll);
        window.until("not ended", |window| {
            window.local.save_all.is_empty() && window.local.saves.is_empty()
        });
    };
    run(&mut window);
    let is_left = |name: &String| is(&place, name, "word\n");
    let left: Vec<_> = names().into_iter().filter(is_left).collect();
    assert!(!left.is_empty() && left.len() < TABS, "{left:?}");
    let others = names().into_iter().filter(|name| !left.contains(name));
    for name in others {
        assert_eq!(place.read(&name), "textnewest \n");
    }
    for name in &left {
        let tab = window.tab(name);
        window.until("not opened again", |window| !window.local.settling(tab));
        let state = window.local.state(tab).unwrap();
        assert!(state.screen.message.ends_with(NEWER_EDITS_LOST));
    }
    run(&mut window);
    assert!(left.iter().all(|name| is(&place, name, "text\n")));
}

/// C10: restored edits stay when what was typed after them can not be written.
#[test]
fn restored_edits_of_a_lost_tab_stay_without_newer_ones() {
    let place = Place::new();
    let mut window = restored(&place);
    window.back_up();
    window.replace("text", "more");
    let name = window.lose_histories();
    window.profile.fail(IoPoint::BackupWrite);
    assert_eq!(window.text(&name), "text\n");
    let told = format!("Restored your unsaved edits to {name}. {NEWER_EDITS_LOST}");
    assert_eq!(window.message(), told);
    window.kill();
    assert_eq!(place.after_start(&name), unsaved("text\n"));
}

/// C10: the newest edits come back, also those that no backup has yet.
#[test]
fn the_newest_edits_of_a_lost_tab_come_back() {
    for has_backup in [true, false] {
        let place = Place::new();
        let mut window = changed(&place);
        if has_backup {
            window.back_up();
            window.replace("text", "newest");
        }
        let newest = if has_backup { "newest\n" } else { "text\n" };
        let name = window.lose_histories();
        assert_eq!(window.text(&name), newest);
        let restored = format!("Restored your unsaved edits to {name}");
        assert_eq!(window.message(), restored);
        window.kill();
        assert_eq!(place.after_start(&name), unsaved(newest));
    }
}

/// C10: when they can not be written any more, the tab says so and has the older ones.
#[test]
fn a_lost_tab_says_that_its_newest_edits_are_missing() {
    let place = Place::new();
    let mut window = changed(&place);
    window.back_up();
    window.replace("text", "newest");
    let name = window.lose_histories();
    window.profile.fail(IoPoint::BackupWrite);
    assert_eq!(window.text(&name), "text\n");
    let told = format!("Restored your unsaved edits to {name}. {NEWER_EDITS_LOST}");
    assert_eq!(window.message(), told);
    window.profile.fail(None);
    window.back_up();
    window.kill();
    assert_eq!(place.after_start(&name), unsaved("text\n"));
}

/// C10: the same when their text is lost too, and the last backup is in the working files
/// of before.
#[test]
fn a_lost_tab_comes_back_from_the_files_of_before() {
    let place = Place::new();
    let mut window = changed(&place);
    let name = window.lose_newest();
    assert_eq!(window.text(&name), "text\n");
    let told = format!("Restored your unsaved edits to {name}. {NEWER_EDITS_LOST}");
    assert_eq!(window.message(), told);
    window.kill();
    assert_eq!(place.after_start(&name), unsaved("text\n"));
}

/// C10: Quit and Save All write the edits of such a tab, and nobody says that they are
/// lost.
#[test]
fn a_lost_tab_is_saved_from_its_backup() {
    let place = Place::new();
    let mut window = changed(&place);
    window.back_up();
    window.replace("text", "newest");
    window.lose_histories();
    window.act(Action::SaveAll);
    let all_saved = |_: &mut Window| names().iter().all(|name| place.read(name) == "newest\n");
    window.until("not saved", all_saved);
    window.until("not ended", |window| window.local.save_all.is_empty());
    assert_eq!(window.alerts, [""; 0]);

    window.replace("newest", "last");
    let name = window.lose_histories();
    let names = names();
    let answers: Vec<_> = names.iter().map(|name| (&**name, Answer::Save)).collect();
    assert_eq!(window.quit_with(&answers), None);
    assert_eq!(place.read(&name), "last\n");
    window.local.last_backup();
    window.local.close();
    place.is_clean();
}

/// C10: restored edits that nobody has changed are on the row of their tab, and are
/// loaded from there.
#[test]
fn restored_edits_of_a_lost_tab_come_from_its_row() {
    let place = Place::new();
    let mut window = restored(&place);
    window.back_up();
    let name = window.lose_histories();
    assert_eq!(window.text(&name), "text\n");
    let restored = format!("Restored your unsaved edits to {name}");
    assert_eq!(window.message(), restored);
    let row = window.local.file_row(window.tab(&name)).unwrap();
    window.back_up();
    let list = window.local.shared.as_ref().unwrap().backup.list().clone();
    assert!(list.entry(row).is_none());
    window.close(&name, Discard).unwrap();
    window.kill();
    assert_eq!(place.after_start(&name), saved("word\n"));
}

/// C4, C6: restored edits that are part of the text of such a tab end with it.
#[test]
fn restored_edits_of_a_lost_tab_end_with_it() {
    for answer in [Discard, Save] {
        let place = Place::new();
        let mut window = restored(&place);
        window.replace("text", "more");
        let name = window.lose_histories();
        assert_eq!(window.text(&name), "more\n");
        let expected = match answer {
            Discard => {
                window.close(&name, Discard).unwrap();
                "word\n"
            }
            _ => {
                assert_eq!(window.save(), SaveResult::Saved);
                window.until("not ended", |window| window.local.ending_kept.is_empty());
                "more\n"
            }
        };
        window.kill();
        let mut window = place.start(&[&name]);
        assert_eq!(window.text(&name), expected);
        assert!(!window.is_modified(&name));
        let sought = Sought::Files(None, vec![place.path(&name)]);
        let shared = window.local.shared.as_ref().unwrap();
        let look = move |registry: &mut Registry| registry.with_edits(&sought);
        assert!(shared.profile().call(look).unwrap().is_empty());
        window.kill();
    }
}

/// C7: restored edits that the user has undone stay beside what was typed then, until
/// that is saved.
#[test]
fn undone_edits_of_a_lost_tab_stay() {
    let undone = |place: &Place| {
        let mut window = restored(place);
        for name in names() {
            window.show(&name);
            window.command(Command::Undo);
            window.act(Action::Insert("x ".into()));
        }
        let name = window.lose_histories();
        assert_eq!(window.text(&name), "wordx \n");
        (window, name)
    };
    let place = Place::new();
    let (mut window, name) = undone(&place);
    assert_eq!(window.save(), SaveResult::Saved);
    window.until("not ended", |window| window.local.ending_kept.is_empty());
    assert!(window.local.kept_on_row(window.tab(&name)).is_none());

    // The user can also undo them after the tab is back.
    let undone_later = |place: &Place| {
        let mut window = restored(place);
        window.replace("text", "more");
        let name = window.lose_histories();
        assert_eq!(window.text(&name), "more\n");
        window.command(Command::Undo);
        window.act(Action::Insert("x ".into()));
        let text = window.text(&name);
        (window, name, text)
    };
    let first = |place: &Place| {
        let (window, name) = undone(place);
        (window, name, "wordx \n".to_owned())
    };
    for undone in [&first as &dyn Fn(&Place) -> _, &undone_later] {
        let place = Place::new();
        let (mut window, name, typed) = undone(&place);
        window.back_up();
        window.kill();
        let mut window = place.start(&[]);
        let recovered = window.session("Recovered edits");
        let mut texts = Vec::new();
        for session in window.sessions() {
            window.act(Action::SelectSession(session));
            if window.labels().contains(&name) {
                texts.push((session == recovered, window.text(&name)));
            }
        }
        texts.sort();
        // What does not contain them has not taken their place.
        assert_eq!(texts, [(false, "text\n".to_owned()), (true, typed)]);
        window.kill();
    }
}
