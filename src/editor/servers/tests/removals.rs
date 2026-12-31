//! Delete in the folder of a session on a server.

use super::{
    super::noted::{Noted, note},
    entries::{Gate, rename},
    *,
};
use crate::editor::shared::{Confirmed, DeleteReply, ROOT_NOT_DELETED};
use std::{
    ffi::OsStr,
    os::unix::{ffi::OsStrExt, fs::symlink},
};

impl Window {
    /// Look at this entry as the panel does before it asks the user.
    fn noted(&self, path: &Path) -> Arc<Noted> {
        let noted = note(&self.files(), path, None, &mut |_, _| {}, &|| false);
        Arc::new(noted.unwrap())
    }

    /// The user confirms to delete this in the folder `root`, and can give it up
    /// with what this returns.
    fn confirm(
        &mut self,
        path: &Path,
        root: &Path,
        noted: &Arc<Noted>,
        lost: Option<&[&Path]>,
    ) -> Cancellation {
        self.told();
        let cancel = Cancellation::default();
        let lost = lost.map(|lost| lost.iter().map(|&path| path.to_owned()).collect());
        self.act(Action::FolderDelete(DeleteRequest {
            id: 7,
            path: path.to_owned(),
            root: root.to_owned(),
            entry: Confirmed::There(web1(), noted.clone()),
            confirmed: lost,
            cancel: cancel.clone(),
        }));
        cancel
    }

    /// The first answer that says how it goes on.
    #[track_caller]
    fn reply(&mut self) -> DeleteReply {
        let mut reply = None;
        self.until("no reply", |window| {
            for event in window.inbox.try_iter() {
                match event {
                    Event::FolderDelete(id, DeleteReply::Progress(_)) => assert_eq!(id, 7),
                    Event::FolderDelete(id, answer) => {
                        assert_eq!(id, 7);
                        reply = Some(answer);
                        break;
                    }
                    _ => {}
                }
            }
            reply.is_some()
        });
        reply.unwrap()
    }

    /// How the deletion ended that has just begun.
    #[track_caller]
    fn end(&mut self) -> Result<usize, String> {
        assert_eq!(self.reply(), DeleteReply::Started);
        match self.reply() {
            DeleteReply::Done(result) => {
                if let Err(reason) = &result {
                    assert_eq!(self.message(), reason);
                }
                result
            }
            other => panic!("{other:?}"),
        }
    }

    /// Delete this as it is now.
    #[track_caller]
    fn delete(&mut self, path: &Path, root: &Path) -> Result<usize, String> {
        let noted = self.noted(path);
        self.confirm(path, root, &noted, None);
        self.end()
    }

    /// Why this is not deleted.
    #[track_caller]
    fn not_deleted(&mut self, path: &Path, root: &Path) -> String {
        let noted = self.noted(path);
        self.confirm(path, root, &noted, None);
        match self.reply() {
            DeleteReply::Refused(reason) => reason,
            other => panic!("{other:?}"),
        }
    }
}

/// The labels of files with unsaved edits, and their paths.
fn unsaved(reply: DeleteReply) -> Vec<(String, PathBuf)> {
    match reply {
        DeleteReply::Unsaved(files) => files
            .into_iter()
            .map(|file| (file.label, file.path))
            .collect(),
        other => panic!("{other:?}"),
    }
}

/// A file, a folder, a link and names of odd bytes. A tab of what is gone keeps
/// its text.
#[test]
fn an_entry_of_a_server_is_deleted() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let outside = setup.remote.path("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("kept.txt"), "kept\n").unwrap();
    symlink(&outside, site.join("link")).unwrap();
    let odd: &OsStr = OsStrExt::from_bytes(b"-r \xff\n ");
    // macOS has no such names.
    let has_odd = fs::write(site.join(odd), "").is_ok();
    window.open(&[&site.join("logs/a.txt")]);
    let tab = window.tab("a.txt");

    assert_eq!(window.delete(&site.join("notes.txt"), &site), Ok(1));
    assert_eq!(window.message(), "Deleted notes.txt on web1.");
    assert_eq!(window.delete(&site.join("link"), &site), Ok(1));
    assert_eq!(window.delete(&site.join("logs"), &site), Ok(4));
    assert_eq!(window.message(), "Deleted logs on web1.");
    if has_odd {
        assert_eq!(window.delete(&site.join(odd), &site), Ok(1));
    }
    assert_eq!(fs::read_dir(&site).unwrap().count(), 0);
    assert_eq!(fs::read(outside.join("kept.txt")).unwrap(), b"kept\n");
    assert_eq!(window.tab("a.txt"), tab);
    assert_eq!(window.text(), "one\n");
    window.close();
}

/// Nothing is removed but what the user was asked about.
#[test]
fn what_changed_since_the_question_stays() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let changed = |name: &str| Err(format!("{name} changed on web1; nothing was deleted"));

    let notes = site.join("notes.txt");
    let noted = window.noted(&notes);
    fs::write(&notes, "one and more\n").unwrap();
    window.confirm(&notes, &site, &noted, None);
    assert_eq!(window.end(), changed("notes.txt"));
    assert_eq!(fs::read(&notes).unwrap(), b"one and more\n");

    // The folder is a link by now, to one that looks the same.
    let logs = site.join("logs");
    let other = setup.remote.path("other");
    let noted = window.noted(&logs);
    fs::rename(&logs, &other).unwrap();
    symlink(&other, &logs).unwrap();
    window.confirm(&logs, &site, &noted, None);
    assert_eq!(window.end(), changed("logs"));
    assert!(other.join("a.txt").exists() && other.join("old/b.txt").exists());

    // A folder above it is one.
    let old = logs.join("old");
    let noted = window.noted(&old);
    let third = setup.remote.path("third");
    fs::create_dir_all(third.join("old")).unwrap();
    fs::write(third.join("old/b.txt"), "one\n").unwrap();
    fs::remove_file(&logs).unwrap();
    symlink(&third, &logs).unwrap();
    window.confirm(&old, &site, &noted, None);
    let reply = window.reply();
    assert_eq!(reply, DeleteReply::Refused(changed("old").unwrap_err()));
    assert!(other.join("old/b.txt").exists() && third.join("old/b.txt").exists());

    // What came since stays, and the folder with it.
    let noted = window.noted(&third);
    fs::write(third.join("old/new.txt"), "new\n").unwrap();
    window.confirm(&third, &site, &noted, None);
    assert_eq!(
        window.end(),
        Err("Could not delete third/old: it is not empty. 1 item was deleted.".into())
    );
    assert_eq!(fs::read(third.join("old/new.txt")).unwrap(), b"new\n");

    // Somebody else has deleted it.
    let noted = window.noted(&notes);
    fs::remove_file(&notes).unwrap();
    window.confirm(&notes, &site, &noted, None);
    let reply = window.reply();
    assert_eq!(
        reply,
        DeleteReply::Refused("notes.txt no longer exists.".into())
    );
    window.close();
}

/// Someone puts a link in the place of a folder that ede is about to empty.
#[test]
fn a_swapped_folder_stops_the_deletion() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let outside = setup.remote.path("outside");
    fs::create_dir_all(outside.join("old")).unwrap();
    for name in ["a.txt", "old/b.txt"] {
        fs::write(outside.join(name), "kept\n").unwrap();
    }
    let logs = site.join("logs");
    let noted = window.noted(&logs);
    let (from, away, to) = (logs.clone(), site.join("away"), outside.clone());
    window.files().at_each_step(move |step| {
        // The files are gone when the folder `old` is looked at.
        if step == Step::Check && !from.join("old/b.txt").exists() && !away.exists() {
            fs::rename(&from, &away).unwrap();
            symlink(&to, &from).unwrap();
        }
        Ok(())
    });
    window.confirm(&logs, &site, &noted, None);
    let end = window.end();
    assert_eq!(
        end,
        Err("logs changed on web1; deletion stopped after 2 entries".into())
    );
    for name in ["a.txt", "old/b.txt"] {
        assert_eq!(fs::read(outside.join(name)).unwrap(), b"kept\n");
    }
    window.close();
}

/// The opened folder stays, and what holds it, however the path is spelled.
#[test]
fn the_opened_folder_stays() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    // Below the opened folder this leads to the one that it is in.
    symlink("..", site.join("up")).unwrap();
    assert_eq!(
        window.not_deleted(&site.join("up/site"), &site),
        ROOT_NOT_DELETED
    );
    assert_eq!(window.not_deleted(&site, &site), ROOT_NOT_DELETED);
    assert!(site.join("notes.txt").exists());
    assert_eq!(window.delete(&site.join("up"), &site), Ok(1));
    assert!(site.join("notes.txt").exists());
    window.close();
}

/// The user is asked again about unsaved edits, in every session and every
/// window that is on the server, by any way to the file. Another server's file
/// with the same path does not matter.
#[test]
fn unsaved_edits_in_it_ask_again() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    symlink("logs", site.join("way")).unwrap();
    let logs = site.join("logs");
    let (a, b) = (logs.join("a.txt"), site.join("way/old/b.txt"));
    let mut other = setup.window();
    let here = other.first();
    other.open_on(&web1(), &[&b]);
    other.insert("other ");
    other.settled();
    window.open(&[&a, &site.join("notes.txt")]);
    window.insert("not in it ");
    let tab = window.tab("a.txt");
    window.act(Action::Switch(tab));
    window.settled();
    window.insert("mine ");
    window.settled();

    let noted = window.noted(&logs);
    window.confirm(&logs, &site, &noted, None);
    let asked = unsaved(window.reply());
    let expected = [
        ("a.txt in logs".to_owned(), a.clone()),
        ("b.txt in way/old".to_owned(), b.clone()),
    ];
    assert_eq!(asked, expected);
    // Only one of them was named.
    window.confirm(&logs, &site, &noted, Some(&[&a]));
    assert_eq!(unsaved(window.reply()), expected);
    assert!(a.exists());
    window.confirm(&logs, &site, &noted, Some(&[&a, &b]));
    assert_eq!(window.end(), Ok(4));
    assert!(!logs.exists());
    assert_eq!(window.text(), "mine one\n");
    assert_eq!(other.text(), "other one\n");

    // The link that one of them came through.
    let noted = window.noted(&site.join("way"));
    window.confirm(&site.join("way"), &site, &noted, None);
    assert_eq!(unsaved(window.reply()), expected[1..]);

    // One that comes up while the deletion waits for its turn, through a link
    // that nobody has asked the server about.
    symlink("logs", site.join("by")).unwrap();
    fs::create_dir(&logs).unwrap();
    fs::write(&a, "two\n").unwrap();
    fs::write(logs.join("late.txt"), "three\n").unwrap();
    let noted = window.noted(&logs);
    let lock = window.save_lock();
    window.confirm(&logs, &site, &noted, None);
    window.until("does not wait", |window| {
        window.local.servers.removals[0].waits_for_lock()
    });
    let late = site.join("by/late.txt");
    other.open_on(&web1(), &[&late]);
    other.insert("late ");
    other.settled();
    drop(lock);
    let asked = unsaved(window.reply());
    assert!(asked.iter().any(|(_, path)| *path == late), "{asked:?}");
    assert!(a.exists());

    // The same path on this computer is another file.
    let free = site.join("free.txt");
    fs::write(&free, "local\n").unwrap();
    other.act(Action::SelectSession(here));
    other.act(Action::Open(free.clone()));
    other.settled();
    other.insert("here ");
    other.settled();
    assert_eq!(window.delete(&free, &site), Ok(1));
    window.close();
    other.close();
}

/// What is saved to a folder must not be deleted right after it.
#[test]
fn a_save_and_a_deletion_do_not_meet() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let logs = site.join("logs");
    let a = logs.join("a.txt");
    window.open(&[&a, &site.join("notes.txt")]);
    let tab = window.tab("a.txt");
    window.act(Action::Switch(tab));
    window.settled();
    window.insert("new ");
    let wait = "Wait for a.txt to finish saving.";

    // A save that goes on, and one that waits for the server.
    let gate = Gate::at(&window, Step::Confirm);
    window.ask_to_save();
    gate.reached(&mut window);
    assert_eq!(window.not_deleted(&logs, &site), wait);
    drop(gate);
    window.saved();
    window.files().at_each_step(|_| Ok(()));

    // The deletion goes on, and a save there is refused.
    let noted = window.noted(&logs);
    let gate = Gate::at(&window, Step::LookAgain);
    window.confirm(&logs, &site, &noted, None);
    assert_eq!(window.reply(), DeleteReply::Started);
    gate.reached(&mut window);
    window.insert("more ");
    for action in [
        Action::Save(None),
        Action::Save(Some(logs.join("old/new.txt"))),
    ] {
        window.told();
        window.act(action);
        let told = window.told();
        assert!(!told.is_empty());
        assert!(
            told.iter()
                .all(|told| told == "Wait for the delete to finish.")
        );
    }
    // Everywhere else it is not.
    let notes = window.tab("notes.txt");
    window.act(Action::Switch(notes));
    window.settled();
    window.insert("new ");
    window.ask_to_save();
    drop(gate);
    window.saved();
    assert_eq!(window.reply(), DeleteReply::Done(Ok(4)));
    assert_eq!(fs::read(site.join("notes.txt")).unwrap(), b"new one\n");
    assert_eq!(fs::read_dir(&site).unwrap().count(), 1);
    window.close();
}

/// A tab that is opened through a link after a deletion has begun can not save
/// into it: only the server knows that the link leads there.
#[test]
fn a_save_through_a_link_does_not_meet_a_deletion() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    symlink("logs", site.join("way")).unwrap();
    let logs = site.join("logs");
    let noted = window.noted(&logs);
    let gate = Gate::at(&window, Step::Check);
    window.confirm(&logs, &site, &noted, None);
    assert_eq!(window.reply(), DeleteReply::Started);
    gate.reached(&mut window);
    let through = site.join("way/old/b.txt");
    window.open(&[&through]);
    window.insert("important ");
    for to in [None, Some(site.join("way/new.txt"))] {
        window.told();
        window.save(to.as_deref());
        // The status row can tell of the deletion again by now, so read what
        // the dialog about the save says.
        let refused = window.inbox.try_iter().find_map(|event| match event {
            Event::Saved(_, SaveResult::Failed, text) => Some(text),
            _ => None,
        });
        let refused = refused.expect("the save is refused");
        assert!(
            refused.contains("Wait for the delete to finish."),
            "{refused}"
        );
    }
    assert_eq!(fs::read(&through).unwrap(), b"one\n");
    assert!(!logs.join("new.txt").exists());
    drop(gate);
    assert_eq!(window.reply(), DeleteReply::Done(Ok(4)));
    // Afterwards the path counts as any other.
    assert_eq!(window.text(), "important one\n");
    fs::create_dir_all(logs.join("old")).unwrap();
    window.save(Some(&site.join("way/old/new.txt")));
    let text = fs::read(logs.join("old/new.txt")).unwrap();
    assert_eq!(text, b"important one\n");
    window.close();
}

/// The save of another window that goes into the folder is waited for.
#[test]
fn the_save_of_another_window_stops_a_deletion() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let (logs, a) = (site.join("logs"), site.join("logs/a.txt"));
    let mut other = setup.window();
    other.open(&[&a]);
    other.insert("other ");
    let gate = Gate::at(&other, Step::Write);
    other.ask_to_save();
    gate.reached(&mut other);
    let wait = "Wait for a.txt to finish saving.";
    assert_eq!(window.not_deleted(&logs, &site), wait);
    drop(gate);
    other.saved();
    assert_eq!(fs::read(&a).unwrap(), b"other one\n");
    other.close();
    window.close();
}

/// A page that is being saved into the folder counts as a save there, although
/// it is no file of the server yet.
#[test]
fn a_page_that_is_saved_into_a_folder_is_waited_for() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let logs = site.join("logs");
    let _pages = window.open_page();
    let page = window.tab("page.txt");
    let saved = logs.join("saved.txt");
    let gate = Gate::at(&window, Step::Write);
    window.act(Action::SaveRemoteCopy(page, saved.clone()));
    gate.reached(&mut window);
    assert_eq!(
        window.not_deleted(&logs, &site),
        "Wait for saved.txt to finish saving."
    );
    assert_eq!(
        window.refused(entries::rename(&logs, "archive")),
        "Wait for logs to finish saving."
    );
    drop(gate);
    window.until("not saved", |window| window.local.export.is_none());
    assert_eq!(fs::read(&saved).unwrap(), b"page\n");
    window.settled();
    window.close();
}

/// The user gives a deletion up that waits for its turn: nothing is deleted. One
/// that has just begun stops, and says how far it came.
#[test]
fn a_deletion_can_be_given_up() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let logs = site.join("logs");
    for at in 0..100 {
        fs::write(logs.join(format!("{at}.log")), "").unwrap();
    }
    let noted = window.noted(&logs);
    let lock = window.save_lock();
    let cancel = window.confirm(&logs, &site, &noted, None);
    window.until("does not wait", |window| {
        window.local.servers.removals[0].waits_for_lock()
    });
    cancel.cancel();
    window.until("still there", |window| {
        window.local.servers.removals.is_empty()
    });
    drop(lock);
    for (step, end) in [
        (
            Step::LookAgain,
            "Delete of logs was stopped. It is still on web1.",
        ),
        (
            Step::Remove,
            "Delete of logs was stopped. Some of it may be gone from web1.",
        ),
    ] {
        assert_eq!(fs::read_dir(&logs).unwrap().count(), 102);
        let gate = Gate::at(&window, step);
        let cancel = window.confirm(&logs, &site, &noted, None);
        assert_eq!(window.reply(), DeleteReply::Started);
        gate.reached(&mut window);
        cancel.cancel();
        drop(gate);
        assert_eq!(window.reply(), DeleteReply::Done(Err(end.into())));
        assert_eq!(window.message(), end);
    }
    assert!(window.away().is_none());
    assert!(fs::read_dir(&logs).unwrap().count() > 60);
    window.close();
}

/// The connection ends after the last request, so that the entry can be gone.
#[test]
fn a_cut_after_the_last_request_leaves_it_open() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let notes = site.join("notes.txt");
    let noted = window.noted(&notes);
    let (cut, gone) = (window.files(), notes.clone());
    window.files().at_each_step(move |step| {
        if step == Step::Remove {
            // The server does it, and its answer does not arrive.
            fs::remove_file(&gone).unwrap();
            let cut = cut.clone();
            thread::spawn(move || cut.cut());
            thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    });
    window.confirm(&notes, &site, &noted, None);
    let end = "Delete of notes.txt was cut off. It may be gone from web1.";
    assert_eq!(window.end(), Err(end.into()));
    window.until("not away", |window| window.away().is_some());
    setup.remote.server.go();
    window.come_back(&setup);
    window.close();
}

/// Without a connection nothing is deleted, not later either. A deletion that
/// loses it in the middle says how far it came.
#[test]
fn a_deletion_needs_the_connection() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let logs = site.join("logs");
    for at in 0..300 {
        fs::write(logs.join(format!("{at}.log")), "").unwrap();
    }
    let noted = window.noted(&logs);
    window.lose(&setup);
    window.confirm(&logs, &site, &noted, None);
    let refused = DeleteReply::Refused("Not connected to web1".into());
    assert_eq!(window.reply(), refused);
    window.come_back(&setup);

    // It ends while the server is asked about the tabs.
    let files = window.files();
    let cut = files.clone();
    files.at_each_step(move |step| {
        if step == Step::LookAgain {
            cut.cut();
        }
        Ok(())
    });
    window.confirm(&logs, &site, &noted, None);
    let nothing = "Delete of logs was cut off. It is still on web1.";
    assert_eq!(window.end(), Err(nothing.into()));
    window.until("not away", |window| window.away().is_some());
    setup.remote.server.go();
    window.come_back(&setup);
    assert_eq!(fs::read_dir(&logs).unwrap().count(), 302);

    // It ends in the middle.
    let files = window.files();
    let cut = files.clone();
    let rounds = Mutex::new(0);
    files.at_each_step(move |step| {
        if step == Step::Remove {
            let mut rounds = rounds.lock().unwrap();
            *rounds += 1;
            if *rounds == 5 {
                cut.cut();
            }
        }
        Ok(())
    });
    window.confirm(&logs, &site, &noted, None);
    let end = window.end().unwrap_err();
    let left = fs::read_dir(&logs).unwrap().count();
    assert!(left > 100, "{left}");
    let start = "Delete of logs was cut off after ";
    let rest = " entries. The rest is still on web1.";
    let count = end
        .strip_prefix(start)
        .and_then(|end| end.strip_suffix(rest));
    assert!(count.is_some(), "{end}");
    window.until("not away", |window| window.away().is_some());
    setup.remote.server.go();
    window.come_back(&setup);
    window.settled();
    assert_eq!(fs::read_dir(&logs).unwrap().count(), left);
    window.close();
}

/// The user leaves the session, and wants to quit.
#[test]
fn a_deletion_is_finished_before_the_end() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let first = window.first();
    let logs = site.join("logs");
    let folder = window.session();
    let noted = window.noted(&logs);
    let gate = Gate::at(&window, Step::LookAgain);
    window.confirm(&logs, &site, &noted, None);
    assert_eq!(window.reply(), DeleteReply::Started);
    gate.reached(&mut window);
    // The connection stays, although no session needs it.
    window.act(Action::SelectSession(first));
    window.close_session(folder);
    assert_eq!(setup.connections(), 1);
    window.act(Action::FinishQuit);
    window.until("does not wait", |window| {
        window.message() == "Waiting for the delete of logs to finish before quitting"
    });
    assert!(!window.local.quit_ready);
    drop(gate);
    window.until("does not quit", |window| window.local.quit_ready);
    assert!(!logs.exists());
    window.close();
}

/// A Mac takes two names for one file. An edited tab that has the other one still
/// makes Delete ask again, and Rename takes it along.
#[test]
fn a_tab_with_another_name_of_the_entry_is_its_tab() {
    for (name, typed) in [
        ("notes.txt", "Notes.TXT"),
        ("caf\u{e9}.txt", "cafe\u{301}.txt"),
    ] {
        let Some(setup) = Setup::new() else { return };
        let (site, mut window) = setup.site();
        let (path, other) = (site.join(name), site.join(typed));
        if name != "notes.txt" {
            fs::write(&path, "one\n").unwrap();
        }
        let is_mac = other.exists();
        // As on a server that takes both names for the same: the other one is
        // found and not listed.
        let appears = |is_there: bool| {
            if is_mac {
            } else if is_there {
                fs::hard_link(&path, &other).unwrap();
            } else {
                fs::remove_file(&other).unwrap();
            }
        };
        appears(true);
        window.open(&[&other]);
        window.insert("mine ");
        appears(false);
        let (from, to) = (path.clone(), other.clone());
        window.files().at_each_step(move |step| {
            match step {
                Step::OtherName if !is_mac => fs::hard_link(&from, &to).unwrap(),
                Step::Listed if !is_mac => fs::remove_file(&to).unwrap(),
                _ => {}
            }
            Ok(())
        });

        let noted = window.noted(&path);
        window.confirm(&path, &site, &noted, None);
        let lost = unsaved(window.reply());
        assert_eq!(lost, [(format!("{typed} in site"), other.clone())]);
        assert!(path.exists());

        let new = site.join("new.txt");
        assert_eq!(window.entry(rename(&path, "new.txt")), Ok(new.clone()));
        window.files().at_each_step(|_| Ok(()));
        assert_eq!(window.tabs(), ["new.txt"]);
        window.save(None);
        assert_eq!(fs::read(&new).unwrap(), b"mine one\n");
        window.close();
    }
}
