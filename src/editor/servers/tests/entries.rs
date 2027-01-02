//! New File, New Folder and Rename in the folder of a session on a server.

use super::*;
use crate::{
    editor::{
        servers::entries::LISTED,
        shared::{MOVED, ROOT_STAYS, ServerAnswer},
    },
    recovery::ServerSaves,
    ssh::files::Error as Failure,
};
use std::{
    ffi::OsStr,
    fs::File,
    os::unix::{ffi::OsStrExt, fs::symlink},
    sync::mpsc::{Sender, channel},
};

/// Holds the work of one connection up at a step, until it is dropped.
pub(super) struct Gate {
    came: Receiver<()>,
    _go: Sender<()>,
}

impl Gate {
    pub(super) fn at(window: &Window, step: Step) -> Self {
        let (coming, came) = channel();
        let (_go, going) = channel::<()>();
        let going = Mutex::new(going);
        window.files().at_each_step(move |at| {
            if at == step {
                let _ = coming.send(());
                // It ends with the gate.
                let _ = going.lock().unwrap().recv();
            }
            Ok(())
        });
        Self { came, _go }
    }

    /// Until something waits there.
    #[track_caller]
    pub(super) fn reached(&self, window: &mut Window) {
        window.until("never came there", |_| self.came.try_recv().is_ok());
    }
}

impl Window {
    /// What a save has at its last steps, in any window with this profile.
    pub(super) fn save_lock(&self) -> ServerSaves {
        let shared = self.local.shared.as_ref().unwrap();
        ServerSaves::try_hold(Some(shared.root())).unwrap().unwrap()
    }
}

impl Setup {
    /// A folder `site` on the server with some files, and a window that has it
    /// open.
    pub(super) fn site(&self) -> (PathBuf, Window) {
        let site = self.remote.path("site");
        fs::create_dir_all(site.join("logs/old")).unwrap();
        for name in ["notes.txt", "logs/a.txt", "logs/old/b.txt"] {
            fs::write(site.join(name), "one\n").unwrap();
        }
        let mut window = self.window();
        window.open_folder(&web1(), &site);
        (site, window)
    }
}

fn new(path: impl AsRef<Path>, directory: bool) -> EntryKind {
    let path = path.as_ref();
    EntryKind::Create {
        folder: path.parent().unwrap().to_owned(),
        name: path.file_name().unwrap().to_owned(),
        directory,
    }
}

pub(super) fn rename(from: impl AsRef<Path>, name: impl AsRef<OsStr>) -> EntryKind {
    EntryKind::Rename {
        from: from.as_ref().to_owned(),
        name: name.as_ref().to_owned(),
    }
}

impl Window {
    pub(super) fn files(&self) -> Files {
        self.connections.hold(&web1()).files().unwrap()
    }

    /// Ask for this as the panel does. `location` is where the folder is.
    fn request_at(&mut self, kind: EntryKind, location: Option<PathBuf>) {
        self.told();
        self.act(Action::FolderEntry(EntryRequest {
            id: 7,
            kind,
            server: Some(web1()),
            location,
        }));
    }

    pub(super) fn request(&mut self, kind: EntryKind) {
        let folder = match &kind {
            EntryKind::Create { folder, .. } => folder.as_path(),
            EntryKind::Rename { from, .. } => from.parent().unwrap(),
        };
        let location = fs::canonicalize(folder).ok();
        self.request_at(kind, location);
    }

    /// The answer to what was asked for, and what the user is told in any case.
    #[track_caller]
    pub(super) fn answer(&mut self) -> (Result<PathBuf, String>, Vec<String>) {
        let (answer, mut told) = self.answer_and_news();
        if answer.was_lost {
            told.push(answer.told);
        }
        (answer.result, told)
    }

    #[track_caller]
    fn answer_and_news(&mut self) -> (ServerAnswer, Vec<String>) {
        let (mut answer, mut told) = (None, Vec::new());
        self.until("no answer", |window| {
            for event in window.inbox.try_iter() {
                match event {
                    Event::FolderEntry(id, result) => {
                        let given = ServerAnswer {
                            id,
                            told: result.clone().unwrap_err(),
                            result,
                            was_lost: false,
                        };
                        assert!(answer.replace(given).is_none());
                    }
                    Event::FolderEntryOnServer(given) => {
                        assert!(answer.replace(given).is_none());
                    }
                    Event::Outcome(text)
                    | Event::Notice(text)
                    | Event::OpenFailed(text)
                    | Event::Failure(text) => {
                        told.push(text);
                    }
                    _ => {}
                }
            }
            answer.is_some()
        });
        let answer = answer.unwrap();
        assert_eq!(answer.id, 7);
        if let Err(reason) = &answer.result {
            assert_eq!(answer.told, *reason);
        }
        (answer, told)
    }

    /// Do this and get the answer.
    #[track_caller]
    pub(super) fn entry(&mut self, kind: EntryKind) -> Result<PathBuf, String> {
        self.request(kind);
        let (answer, told) = self.answer();
        assert_eq!(told, [""; 0]);
        answer
    }

    /// Why this is not done.
    #[track_caller]
    pub(super) fn refused(&mut self, kind: EntryKind) -> String {
        self.entry(kind).unwrap_err()
    }

    /// What the user was told when the connection ended before the answer.
    #[track_caller]
    fn lost(&mut self) -> String {
        let mut lost = None;
        self.until("not lost", |window| {
            for event in window.inbox.try_iter() {
                match event {
                    Event::FolderEntryOnServer(answer) => panic!("{answer:?}"),
                    Event::FolderEntryLost(7, text) => lost = Some(text),
                    _ => {}
                }
            }
            lost.is_some()
        });
        lost.unwrap()
    }

    /// The session that is always there.
    pub(super) fn first(&self) -> Id {
        let profile = self.local.shared.as_ref().unwrap().profile();
        let sessions = profile.call(|registry| registry.page(None)).unwrap();
        sessions
            .iter()
            .find(|session| session.ordinal == 0)
            .unwrap()
            .id
    }

    fn path_of(&self, tab: TabId) -> PathBuf {
        self.local.tab_path(tab).unwrap()
    }
}

/// C5: what is made has the permissions that the server's mask leaves, takes the
/// place of nothing, and a new file can be opened and saved. The panel opens it.
#[test]
fn something_new_is_made_on_the_server() {
    for (mask, of_file, of_folder) in [("umask 022;", 0o644, 0o755), ("umask 007;", 0o660, 0o770)] {
        let Some(remote) = Remote::with_home(mask) else {
            return;
        };
        let setup = Setup::with(remote);
        let (site, mut window) = setup.site();
        let mode = |name: &str| {
            let found = fs::metadata(site.join(name)).unwrap();
            found.permissions().mode() & 0o7777
        };
        let file = site.join("new.txt");
        assert_eq!(window.entry(new(&file, false)), Ok(file.clone()));
        assert_eq!(window.tabs(), [""; 0]);
        window.open(&[&file]);
        assert_eq!(window.tabs(), ["new.txt"]);
        assert_eq!(window.message(), "Opened new.txt from web1");
        assert_eq!(mode("new.txt"), of_file);
        window.insert("text");
        window.save(None);
        assert_eq!(fs::read(&file).unwrap(), b"text");
        assert_eq!(mode("new.txt"), of_file);

        let folder = site.join("docs");
        assert_eq!(window.entry(new(&folder, true)), Ok(folder.clone()));
        assert_eq!(mode("docs"), of_folder);
        assert_eq!(window.tabs(), ["new.txt"]);

        // Inside a folder that a link leads to.
        symlink("logs", site.join("link")).unwrap();
        let through = site.join("link/deep.txt");
        assert_eq!(window.entry(new(&through, false)), Ok(through.clone()));
        assert!(site.join("logs/deep.txt").exists());

        symlink("nowhere", site.join("broken")).unwrap();
        for name in ["notes.txt", "logs", "broken", "link"] {
            for directory in [false, true] {
                let reason = window.refused(new(site.join(name), directory));
                assert_eq!(reason, format!("{name} already exists."));
            }
        }
        assert_eq!(fs::read(site.join("notes.txt")).unwrap(), b"one\n");
        assert!(!site.join("nowhere").exists());
        let lost = window.refused(new(site.join("missing/new.txt"), false));
        assert_eq!(lost, "The folder no longer exists.");
        assert_eq!(window.tabs(), ["new.txt"]);
        window.close();
    }
}

/// C6: the tabs in the renamed folder follow in every session and every window
/// that is on this server, with their edits, also those that name it in another
/// way. The same path on another target is another file.
#[test]
fn tabs_follow_a_rename_on_their_server() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    symlink("site/logs", setup.remote.path("link")).unwrap();
    let web2 = Server::picked("web2", Kind::Target);
    window.open(&[&site.join("logs/a.txt"), &site.join("notes.txt")]);
    let own = window.tab("a.txt");
    window.insert("notes ");
    window.act(Action::Switch(own));
    window.insert("own ");

    let mut other = setup.window();
    let through = setup.remote.path("link/old/b.txt");
    other.open(&[&through]);
    other.insert("other ");
    let (there, second) = (other.session(), other.tab("b.txt"));
    other.open_folder(&web1(), &site.join("logs"));
    let first = other.first();
    other.act(Action::SelectSession(first));
    other.open_on(&web2, &[&site.join("logs/a.txt")]);
    let elsewhere = other.tab("a.txt");
    other.insert("elsewhere ");

    let archive = site.join("archive");
    assert_eq!(
        window.entry(rename(site.join("logs"), "archive")),
        Ok(archive.clone())
    );
    assert!(archive.join("old/b.txt").exists() && !site.join("logs").exists());
    assert_eq!(window.path_of(own), archive.join("a.txt"));
    assert_eq!(window.text(), "own one\n");
    window.save(None);
    assert_eq!(fs::read(archive.join("a.txt")).unwrap(), b"own one\n");

    other.until("does not follow", |other| {
        other.path_of(second) == archive.join("old/b.txt")
    });
    assert_eq!(other.path_of(elsewhere), site.join("logs/a.txt"));
    assert_eq!(other.text(), "elsewhere one\n");
    other.act(Action::SelectSession(there));
    other.settled();
    assert_eq!(other.text(), "other one\n");
    // It gets to know where the file is now, and takes it for the same.
    let real = archive.join("old/b.txt");
    other.local.look_at_file_now();
    other.until("does not find it", |other| {
        let info = other.local.tab.info.as_ref();
        let known = info.and_then(|info| info.file_observation.as_ref());
        assert!(!other.message().contains("Changed"), "{}", other.message());
        known.is_some_and(|known| known.leads_to() == real)
    });
    other.save(None);
    assert_eq!(other.message(), "Saved b.txt to web1");
    let saved = fs::read(archive.join("old/b.txt")).unwrap();
    assert_eq!(saved, b"other one\n");
    // The session that has the renamed folder open.
    let rows = other.rows();
    let folder = format!("logs @ web1 {}", archive.display());
    assert!(rows.contains(&folder), "{rows:?}");

    // One file, whose tab is not on screen.
    let readme = site.join("readme.md");
    let notes = window.tab("notes.txt");
    assert_eq!(
        window.entry(rename(site.join("notes.txt"), "readme.md")),
        Ok(readme.clone())
    );
    window.act(Action::Switch(notes));
    assert_eq!(window.tabs(), ["a.txt", "readme.md"]);
    assert_eq!(window.text(), "notes one\n");
    window.save(None);
    assert_eq!(fs::read(&readme).unwrap(), b"notes one\n");
    assert!(!site.join("notes.txt").exists());
    other.close();
    window.close();
}

/// A tab that names its file without a link follows a rename through one, and
/// takes the file at the new name for its own.
#[test]
fn a_tab_follows_a_rename_through_a_link() {
    let Some(setup) = Setup::new() else { return };
    let (site, window) = setup.site();
    window.close();
    symlink("logs", site.join("way")).unwrap();
    symlink("site", setup.remote.path("www")).unwrap();
    let mut window = setup.window();
    window.open_folder(&web1(), &setup.remote.path("www"));
    let through = setup.remote.path("www");
    for (at, (file, link)) in [
        ("notes.txt", through.join("notes.txt")),
        ("logs/a.txt", site.join("way/a.txt")),
    ]
    .into_iter()
    .enumerate()
    {
        let real = site.join(file);
        window.open(&[&real]);
        let tab = window.tab(real.file_name().unwrap().to_str().unwrap());
        assert_eq!(window.path_of(tab), real);
        let name = format!("other{at}.txt");
        let to = link.with_file_name(&name);
        assert_eq!(window.entry(rename(&link, &name)), Ok(to.clone()));
        assert_eq!(window.path_of(tab), to);
        window.act(Action::Switch(tab));
        window.insert("new ");
        // The look at the file finds nothing that changed.
        window.local.look_at_file_now();
        let moved = real.with_file_name(&name);
        window.until("does not find it", |window| {
            let info = window.local.tab.info.as_ref();
            let known = info.and_then(|info| info.file_observation.as_ref());
            assert!(!window.message().contains("hanged"), "{}", window.message());
            known.is_some_and(|known| known.leads_to() == moved)
        });
        window.save(None);
        assert_eq!(window.message(), format!("Saved {name} to web1"));
        assert_eq!(fs::read(moved).unwrap(), b"new one\n");
    }
    window.close();
}

/// A tab that opens while the rename waits for its turn follows too. It came
/// through a link, so the server has to be asked about it first.
#[test]
fn a_tab_that_opens_meanwhile_follows() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    symlink("site/logs", setup.remote.path("link")).unwrap();
    let lock = window.save_lock();
    window.request(rename(site.join("logs"), "archive"));
    window.until("does not wait", |window| {
        window.local.servers.entries[0].waits_for_lock()
    });
    window.open(&[&setup.remote.path("link/a.txt")]);
    let tab = window.tab("a.txt");
    assert!(site.join("logs").exists());
    drop(lock);
    let archive = site.join("archive");
    assert_eq!(window.answer().0, Ok(archive.clone()));
    assert_eq!(window.path_of(tab), archive.join("a.txt"));
    window.close();
}

/// C6: a rename takes the place of nothing, also of what appears at the last
/// moment, and what can not be renamed stays.
#[test]
fn a_rename_replaces_nothing() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let notes = site.join("notes.txt");
    fs::write(site.join("taken.txt"), "taken").unwrap();
    symlink("nowhere", site.join("broken")).unwrap();
    symlink("..", site.join("up")).unwrap();
    symlink("../..", site.join("logs/out")).unwrap();
    for name in ["taken.txt", "logs", "broken"] {
        for from in [&notes, &site.join("logs/old")] {
            let from = if name == "logs" || from == &notes {
                from.clone()
            } else {
                site.join("up/site/notes.txt")
            };
            if from.parent() != Some(&site) && name == "logs" {
                continue;
            }
            let reason = window.refused(rename(&from, name));
            assert_eq!(reason, format!("{name} already exists."));
        }
    }
    let taken = site.join("late.txt");
    window.files().at_each_step(move |step| {
        if step == Step::Change {
            fs::write(&taken, "late").unwrap();
        }
        Ok(())
    });
    let reason = window.refused(rename(&notes, "late.txt"));
    assert_eq!(reason, "late.txt already exists.");
    let taken = site.join("late");
    window.files().at_each_step(move |step| {
        if step == Step::Change {
            fs::create_dir(&taken).unwrap();
        }
        Ok(())
    });
    let reason = window.refused(rename(site.join("logs"), "late"));
    assert_eq!(reason, "late already exists.");
    window.files().at_each_step(|_| Ok(()));
    assert_eq!(fs::read(site.join("late.txt")).unwrap(), b"late");
    assert_eq!(fs::read(site.join("taken.txt")).unwrap(), b"taken");
    assert_eq!(fs::read(&notes).unwrap(), b"one\n");
    assert!(site.join("logs/old/b.txt").exists());

    for root in [&site, &site.join("up/site")] {
        assert_eq!(window.refused(rename(root, "other")), ROOT_STAYS);
    }
    let through = site.join("logs/out/site/logs");
    assert_eq!(
        window.refused(rename(&through, "other")),
        "logs cannot be renamed through a link that leads back to it."
    );
    assert_eq!(
        window.refused(rename(site.join("gone.txt"), "other")),
        "gone.txt no longer exists."
    );
    // The link itself can be renamed, whatever it leads to.
    let top = site.join("top");
    assert_eq!(
        window.entry(rename(site.join("up"), "top")),
        Ok(top.clone())
    );
    assert_eq!(fs::read_link(top).unwrap(), Path::new(".."));
    window.close();
}

/// A link in the path of the folder leads somewhere else than when the user was
/// asked: nothing is done there.
#[test]
fn a_folder_that_moved_is_not_changed() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let outside = setup.remote.path("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("a.txt"), "outside").unwrap();
    symlink("../outside", site.join("link")).unwrap();
    for (location, is_done) in [
        (Some(site.join("logs")), false),
        // The panel does not know where it is.
        (None, false),
        (Some(outside.clone()), true),
    ] {
        for kind in [
            new(site.join("link/new.txt"), false),
            new(site.join("link/docs"), true),
            rename(site.join("link/a.txt"), "b.txt"),
        ] {
            window.request_at(kind, location.clone());
            let (answer, _) = window.answer();
            assert_eq!(answer.is_ok(), is_done, "{answer:?}");
            assert!(is_done || answer == Err(MOVED.into()));
        }
        let names = fs::read_dir(&outside).unwrap().count();
        assert_eq!(names, if is_done { 3 } else { 1 });
    }
    // In the opened folder it does not have to know.
    window.request_at(rename(site.join("logs/a.txt"), "c.txt"), None);
    assert_eq!(window.answer().0, Ok(site.join("logs/c.txt")));
    window.close();
}

/// C6: nothing in the entry may be on its way to or from the server, in this
/// window or another one.
#[test]
fn a_rename_waits_for_nothing_that_goes_on() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let notes = site.join("notes.txt");
    window.open(&[&notes]);
    window.insert("new ");
    let wait = |name: &str| format!("Wait for {name} to finish saving.");
    let gate = Gate::at(&window, Step::Write);
    window.act(Action::Save(None));
    gate.reached(&mut window);
    window.request(rename(&notes, "other.txt"));
    assert_eq!(window.answer().0, Err(wait("notes.txt")));
    drop(gate);
    window.saved();

    // A new file that is saved into the folder has no tab with a path yet.
    window.act(Action::New);
    window.insert("draft");
    let gate = Gate::at(&window, Step::Write);
    window.act(Action::Save(Some(site.join("logs/draft.txt"))));
    gate.reached(&mut window);
    window.request(rename(site.join("logs"), "other"));
    assert_eq!(window.answer().0, Err(wait("logs")));
    drop(gate);
    window.saved();

    // The save of another window.
    let mut other = setup.window();
    other.open(&[&notes]);
    other.insert("other ");
    let gate = Gate::at(&other, Step::Write);
    other.act(Action::Save(None));
    gate.reached(&mut other);
    window.request(rename(&notes, "other.txt"));
    assert_eq!(window.answer().0, Err(wait("notes.txt")));
    drop(gate);
    other.saved();
    assert_eq!(fs::read(&notes).unwrap(), b"other new one\n");

    // A file that is being read.
    let gate = Gate::at(&window, Step::Read);
    let hold = window.connections.hold(&web1());
    let (path, leads_to) = (site.join("logs/a.txt"), site.join("logs/a.txt"));
    window.act(Action::OpenOnServer(hold, path, leads_to));
    gate.reached(&mut window);
    window.request(rename(site.join("logs"), "other"));
    let reason = "Wait for a.txt to finish opening.";
    assert_eq!(window.answer().0, Err(reason.into()));
    drop(gate);
    window.settled();
    assert!(site.join("logs").exists() && notes.exists());

    // A tab for the new name, which is gone from the server.
    window.open(&[&notes]);
    fs::remove_file(site.join("logs/a.txt")).unwrap();
    fs::rename(&notes, site.join("logs/notes.txt")).unwrap();
    window.open(&[&site.join("logs/notes.txt")]);
    assert_eq!(
        window.entry(rename(site.join("logs/notes.txt"), "a.txt")),
        Err("A tab for a.txt is already open.".into())
    );
    assert!(site.join("logs/notes.txt").exists());
    other.close();
    window.close();
}

/// A save that is asked for while its file gets another name goes to the new
/// one.
#[test]
fn a_save_during_a_rename_goes_to_the_new_name() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let old = site.join("logs/a.txt");
    window.open(&[&old]);
    let gate = Gate::at(&window, Step::Change);
    window.request(rename(site.join("logs"), "archive"));
    gate.reached(&mut window);
    window.insert("new ");
    window.ask_to_save();
    for _ in 0..50 {
        window.local.poll_background();
        assert!(window.local.saving.is_none());
        thread::sleep(Duration::from_millis(1));
    }
    drop(gate);
    window.saved();
    assert_eq!(window.answer().0, Ok(site.join("archive")));
    assert_eq!(window.message(), "Saved a.txt to web1");
    let text = fs::read(site.join("archive/a.txt")).unwrap();
    assert_eq!(text, b"new one\n");
    assert!(!old.exists());
    window.close();
}

/// Another window begins to save the file after the rename was found to be fine:
/// the server renames it back, and that save finds its file.
#[test]
fn a_rename_that_tabs_can_not_follow_is_taken_back() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let notes = site.join("notes.txt");
    window.open(&[&notes]);
    window.insert("unsaved ");
    let mut other = setup.window();
    other.open(&[&notes]);
    other.insert("other ");
    let renaming = Gate::at(&window, Step::Change);
    window.request(rename(&notes, "other.txt"));
    renaming.reached(&mut window);
    let saving = Gate::at(&other, Step::Write);
    other.act(Action::Save(None));
    saving.reached(&mut other);
    drop(renaming);
    let reason = "Wait for notes.txt to finish saving.";
    assert_eq!(window.answer().0, Err(reason.into()));
    assert!(notes.exists() && !site.join("other.txt").exists());
    drop(saving);
    other.saved();
    assert_eq!(other.message(), "Saved notes.txt to web1");
    assert_eq!(fs::read(&notes).unwrap(), b"other one\n");
    assert_eq!(window.path_of(window.tab("notes.txt")), notes);
    assert_eq!(window.text(), "unsaved one\n");
    other.close();
    window.close();
}

impl Setup {
    /// A window that has renamed `notes.txt` to `other.txt` and can not have its
    /// tab follow, as another window saves that file. `meanwhile` is done before
    /// the server gives the entry its old name back. With the answer to the
    /// rename, and the other window, which can go on when the gate is dropped.
    fn taken_back(
        &self,
        meanwhile: impl Fn(&Files) -> Result<(), Failure> + Send + Sync + 'static,
    ) -> (Window, Window, Gate, String) {
        let (site, mut window) = self.site();
        let notes = site.join("notes.txt");
        window.open(&[&notes]);
        let mut other = self.window();
        other.open(&[&notes]);
        other.insert("other ");
        let (coming, came) = channel();
        let (go, going) = channel::<()>();
        let going = Mutex::new((going, false));
        let files = window.files();
        window.files().at_each_step(move |step| {
            if step != Step::Change {
                return Ok(());
            }
            let mut turn = going.lock().unwrap();
            if std::mem::replace(&mut turn.1, true) {
                return meanwhile(&files);
            }
            let _ = coming.send(());
            let _ = turn.0.recv();
            Ok(())
        });
        window.request(rename(&notes, "other.txt"));
        window.until("never came there", |_| came.try_recv().is_ok());
        let saving = Gate::at(&other, Step::Write);
        other.act(Action::Save(None));
        saving.reached(&mut other);
        drop(go);
        let reason = window.answer().0.unwrap_err();
        assert_eq!(window.path_of(window.tab("notes.txt")), notes);
        (window, other, saving, reason)
    }
}

/// Somebody takes the old name before the server can give it back: that stays,
/// and the user hears what the entry is called now.
#[test]
fn a_rename_that_is_taken_back_replaces_nothing() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.path("site/notes.txt");
    let taken = notes.clone();
    let (window, mut other, saving, reason) = setup.taken_back(move |_| {
        fs::write(&taken, "somebody else\n").unwrap();
        Ok(())
    });
    assert!(reason.starts_with("Renamed, but open tabs could not follow"));
    assert_eq!(fs::read(&notes).unwrap(), b"somebody else\n");
    let renamed = notes.with_file_name("other.txt");
    assert_eq!(fs::read(renamed).unwrap(), b"one\n");
    drop(saving);
    other.saved();
    assert_eq!(fs::read(&notes).unwrap(), b"somebody else\n");
    other.close();
    window.close();
}

/// The connection ends while the server renames the entry back: ede says that it
/// does not know what the entry is called.
#[test]
fn a_rename_can_be_cut_off_while_it_is_taken_back() {
    let Some(setup) = Setup::new() else { return };
    let (window, other, saving, reason) = setup.taken_back(|files| {
        files.cut();
        Err(Failure::Gone)
    });
    assert_eq!(
        reason,
        "Open tabs could not follow the rename of notes.txt. Connection to web1 lost \
         while ede renamed it back: it is notes.txt or other.txt there."
    );
    drop(saving);
    other.close();
    window.close();
}

/// C8: without a connection nothing is done, now or later.
#[test]
fn nothing_is_changed_without_a_connection() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let kinds = || {
        [
            new(site.join("new.txt"), false),
            new(site.join("docs"), true),
            rename(site.join("notes.txt"), "other.txt"),
        ]
    };
    let refused = |window: &mut Window| {
        for kind in kinds() {
            assert_eq!(window.refused(kind), "Not connected to web1");
        }
        assert!(window.local.servers.entries.is_empty());
    };
    // It tries again by itself.
    window.lose(&setup);
    refused(&mut window);
    window.come_back(&setup);
    // The user has ended it.
    window.act(Action::Disconnect(web1()));
    window.until("still there", |window| {
        matches!(window.away(), Some(Away::Disconnected))
    });
    refused(&mut window);
    window.reconnect();
    window.until("not back", |window| window.away().is_none());
    // The session was there before this window.
    let session = window.session();
    let mut other = setup.window();
    other.act(Action::SelectSession(session));
    refused(&mut other);
    for window in [&mut window, &mut other] {
        for _ in 0..50 {
            window.local.poll_background();
            thread::sleep(Duration::from_millis(1));
        }
    }
    let mut names: Vec<_> = fs::read_dir(&site).unwrap().collect();
    names.sort_by_key(|entry| entry.as_ref().unwrap().file_name());
    let names = names.into_iter().map(|entry| entry.unwrap().file_name());
    assert_eq!(names.collect::<Vec<_>>(), ["logs", "notes.txt"]);
    other.close();
    window.close();
}

/// C9: the connection ends before the answer. Once the server is back, ede says
/// what has become of it, and the tabs follow a rename that was done.
#[test]
fn a_change_without_an_answer_is_looked_at_later() {
    let Some(setup) = Setup::new() else { return };
    for is_done in [true, false] {
        let (site, mut window) = setup.site();
        let old = site.join("logs/a.txt");
        window.open(&[&old]);
        let tab = window.tab("a.txt");
        let (file, folder) = (site.join("new.txt"), site.join("docs"));
        let archive = site.join("archive");
        let said =
            |name: &str| format!("Connection to web1 lost. ede checks later whether {name}.");
        for (kind, made, lost, told) in [
            (
                new(&file, false),
                &file,
                said("new.txt was created"),
                ["Created new.txt on web1", "new.txt was not created"],
            ),
            (
                new(&folder, true),
                &folder,
                said("docs was created"),
                ["Created docs on web1", "docs was not created"],
            ),
            (
                rename(site.join("logs"), "archive"),
                &archive,
                said("logs was renamed"),
                ["Renamed logs to archive on web1", "logs was not renamed"],
            ),
        ] {
            let (cut, order) = (window.files(), kind.clone());
            window.files().at_each_step(move |step| {
                if step != Step::Change {
                    return Ok(());
                }
                match &order {
                    _ if !is_done => {}
                    EntryKind::Create {
                        folder,
                        name,
                        directory: true,
                    } => fs::create_dir(folder.join(name)).unwrap(),
                    EntryKind::Create { folder, name, .. } => {
                        File::create(folder.join(name)).unwrap();
                    }
                    EntryKind::Rename { from, name } => {
                        fs::rename(from, from.with_file_name(name)).unwrap();
                    }
                }
                cut.cut();
                Err(Failure::Gone)
            });
            window.request(kind);
            assert_eq!(window.lost(), lost);
            window.until("not away", |window| window.away().is_some());
            setup.remote.server.go();
            assert_eq!(window.path_of(tab), old);
            window.act(Action::Switch(tab));
            window.insert("new ");
            window.ask_to_save();
            window.come_back(&setup);
            let (answer, said) = window.answer();
            let told = told[usize::from(!is_done)];
            assert_eq!(said, [told]);
            assert_eq!(answer, is_done.then(|| made.clone()).ok_or(told.into()));
            assert_eq!(made.exists(), is_done);
            window.saved();
            assert_eq!(window.message(), "Saved a.txt to web1");
            assert_eq!(window.tabs(), ["a.txt"]);
        }
        let now = if is_done { archive.join("a.txt") } else { old };
        assert_eq!(window.path_of(tab), now);
        assert_eq!(fs::read(&now).unwrap(), b"new new new one\n");
        window.close();
        fs::remove_dir_all(site).unwrap();
    }
}

impl Window {
    /// Cut the connection off at the next request that changes something, after
    /// `then` has happened on the server.
    fn cut_at_change(&self, then: impl Fn() + Send + Sync + 'static) {
        let cut = self.files();
        self.files().at_each_step(move |step| {
            if step != Step::Change {
                return Ok(());
            }
            then();
            cut.cut();
            Err(Failure::Gone)
        });
    }

    /// Have the server back after such a cut.
    fn back_after_cut(&mut self, setup: &Setup) {
        self.until("not away", |window| window.away().is_some());
        setup.remote.server.go();
        self.come_back(setup);
    }
}

/// After a cut the names on the server do not always tell what became of a
/// request, as others work there too. Then ede says so.
#[test]
fn names_that_others_took_leave_it_open() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let file = site.join("logs/a.txt");
    window.open(&[&file]);
    let tab = window.tab("a.txt");
    let old = file.clone();
    window.cut_at_change(move || {
        fs::rename(&old, old.with_file_name("a.1")).unwrap();
        fs::write(&old, "new log\n").unwrap();
    });
    window.request(rename(&file, "a.1"));
    window.back_after_cut(&setup);
    let open = "Unable to check whether a.txt was renamed: both a.txt and a.1 exist.";
    assert_eq!(window.answer(), (Err(open.into()), vec![open.into()]));
    assert_eq!(window.path_of(tab), file);
    for name in ["a.txt", "a.1"] {
        assert!(site.join("logs").join(name).exists());
    }
    let old = file.clone();
    window.cut_at_change(move || fs::remove_file(&old).unwrap());
    window.request(rename(&file, "a.2"));
    window.back_after_cut(&setup);
    let open = "Unable to check whether a.txt was renamed: neither a.txt nor a.2 exists.";
    assert_eq!(window.answer().0, Err(open.into()));

    // What was there before is not something that ede made.
    fs::write(site.join(".env"), "secret").unwrap();
    window.cut_at_change(|| {});
    for directory in [false, true] {
        let reason = window.refused(new(site.join(".env"), directory));
        assert_eq!(reason, ".env already exists.");
    }
    assert!(window.away().is_none());
    window.close();
}

/// A rename whose answer got lost is not taken back when tabs can not follow it
/// after the reconnect: another window works with the new name by then.
#[test]
fn a_rename_is_not_taken_back_later() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let (old, renamed) = (site.join("logs/a.txt"), site.join("logs/b.txt"));
    window.open(&[&old]);
    let mut other = setup.window();
    other.act(Action::SelectSession(window.session()));
    let (from, to) = (old.clone(), renamed.clone());
    window.cut_at_change(move || fs::rename(&from, &to).unwrap());
    window.request(rename(&old, "b.txt"));
    // It keeps the lock for the saves until then.
    window.lost();
    window.until("not away", |window| window.away().is_some());
    other.open(&[&renamed]);
    other.insert("other ");
    other.save(None);
    assert_eq!(other.message(), "Saved b.txt to web1");
    window.back_after_cut(&setup);
    let (answer, told) = window.answer();
    let reason = answer.unwrap_err();
    assert!(
        reason.starts_with("Renamed, but open tabs could not follow"),
        "{reason}"
    );
    assert_eq!(told, [reason]);
    assert_eq!(fs::read(&renamed).unwrap(), b"other one\n");
    assert!(!old.exists());
    other.close();
    window.close();
}

/// What keeps ede from asking after the reconnect does not end the matter: the
/// user gets an answer, and the tabs follow.
#[test]
fn a_lost_answer_is_asked_for_until_it_is_there() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let (old, renamed) = (site.join("logs/a.txt"), site.join("logs/b.txt"));
    window.open(&[&old]);
    let tab = window.tab("a.txt");
    let (from, to) = (old.clone(), renamed.clone());
    window.cut_at_change(move || fs::rename(&from, &to).unwrap());
    window.request(rename(&old, "b.txt"));
    assert!(window.lost().contains("ede checks later"));
    window.until("not away", |window| window.away().is_some());
    let waits = |window: &mut Window| {
        for _ in 0..100 {
            window.local.poll_background();
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(window.local.servers.entries.len(), 1);
        assert_eq!(window.path_of(tab), old);
    };
    // The lock can not be opened, and then a save has it.
    let lock = setup.options().root.join("server-save.lock");
    let aside = lock.with_extension("aside");
    fs::rename(&lock, &aside).unwrap();
    fs::create_dir(&lock).unwrap();
    setup.remote.server.go();
    window.come_back(&setup);
    waits(&mut window);
    fs::remove_dir(&lock).unwrap();
    fs::rename(&aside, &lock).unwrap();
    let held = window.save_lock();
    waits(&mut window);
    drop(held);
    assert_eq!(window.answer().0, Ok(renamed.clone()));
    assert_eq!(window.path_of(tab), renamed);
    window.close();
}

/// The user has gone to another session, or wants to quit, before the server
/// has answered.
#[test]
fn an_answer_finds_the_user_elsewhere() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let here = window.session();
    window.open(&[&site.join("logs/a.txt")]);
    let tab = window.tab("a.txt");
    for (kind, path, told) in [
        (
            new(site.join("new.txt"), false),
            Ok(site.join("new.txt")),
            "Created new.txt on web1",
        ),
        (
            rename(site.join("logs"), "archive"),
            Ok(site.join("archive")),
            "Renamed logs to archive on web1",
        ),
        (
            rename(site.join("archive"), "notes.txt"),
            Err("notes.txt already exists.".into()),
            "notes.txt already exists.",
        ),
    ] {
        let step = match kind {
            EntryKind::Create { .. } => Step::Change,
            EntryKind::Rename { .. } => Step::Look,
        };
        let gate = Gate::at(&window, step);
        window.request(kind);
        gate.reached(&mut window);
        let first = window.first();
        window.act(Action::SelectSession(first));
        drop(gate);
        let (answer, news) = window.answer_and_news();
        assert_eq!((answer.result, &*answer.told), (path, told));
        assert_eq!((answer.was_lost, news), (false, Vec::new()));
        window.act(Action::SelectSession(here));
        assert_eq!(window.tabs(), ["a.txt"]);
    }
    assert_eq!(window.path_of(tab), site.join("archive/a.txt"));
    window.close();
}

/// C11: names are bytes, and ede changes nothing about them.
#[test]
fn names_keep_their_bytes() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    let mut names: Vec<&[u8]> = vec![b"-rf", b" a  b ", b"it's", b"a\nb", b"%20?#", b"*"];
    if cfg!(target_os = "linux") {
        names.push(b"\xff\xfe");
    }
    for name in names {
        let path = site.join(OsStr::from_bytes(name));
        let other = site.join("other");
        assert_eq!(window.entry(new(&path, true)), Ok(path.clone()));
        assert!(path.is_dir());
        assert_eq!(window.entry(rename(&path, "other")), Ok(other.clone()));
        assert_eq!(
            window.entry(rename(&other, OsStr::from_bytes(name))),
            Ok(path.clone())
        );
        assert!(path.is_dir() && !other.exists());
        fs::remove_dir(path).unwrap();
    }
    window.close();
}

/// C11: a name that differs from another one only in capitals takes its place on
/// no server. An entry can get other capitals where both names are the same.
#[test]
fn capitals_of_a_name_can_change() {
    let sftp = "Subsystem sftp internal-sftp";
    let options = [sftp.to_owned(), format!("{sftp} -P posix-rename")];
    for (at, options) in options.into_iter().enumerate() {
        let Some(remote) = Remote::with(|_| options + "\n") else {
            return;
        };
        let setup = Setup::with(remote);
        let (site, mut window) = setup.site();
        let (old, upper) = (site.join("notes.txt"), site.join("NOTES.txt"));
        window.open(&[&old]);
        window.insert("new ");
        let has_extension = at == 0;
        let is_same = upper.exists();
        if is_same {
            let taken = window.refused(new(&upper, false));
            assert_eq!(taken, "NOTES.txt already exists.");
        } else {
            // Two entries. The new name has one of its own.
            fs::write(&upper, "another").unwrap();
            let taken = window.refused(rename(&old, "NOTES.txt"));
            assert_eq!(taken, "NOTES.txt already exists.");
            assert_eq!(fs::read(&upper).unwrap(), b"another");
            assert_eq!(fs::read(&old).unwrap(), b"one\n");
            // Now as on a server that takes both names for the same: it finds
            // the new one and does not list it.
            let upper = upper.clone();
            window.files().at_each_step(move |step| {
                if step == Step::LookAgain {
                    fs::remove_file(&upper).unwrap();
                }
                Ok(())
            });
        }
        let renamed = window.entry(rename(&old, "NOTES.txt"));
        window.files().at_each_step(|_| Ok(()));
        let names = fs::read_dir(&site).unwrap();
        let names: Vec<_> = names.map(|entry| entry.unwrap().file_name()).collect();
        if !has_extension {
            let reason = "web1 cannot change only the capitals of a name";
            assert_eq!(renamed, Err(reason.into()));
            assert!(names.contains(&"notes.txt".into()));
            window.close();
            continue;
        }
        assert_eq!(renamed, Ok(upper.clone()));
        assert!(names.contains(&"NOTES.txt".into()) && !names.contains(&"notes.txt".into()));
        window.save(None);
        assert_eq!(window.tabs(), ["NOTES.txt"]);
        assert_eq!(fs::read(&upper).unwrap(), b"new one\n");
        window.close();
    }
}

/// The saves to all servers wait while a folder is listed for that, so a huge one
/// is not listed to its end.
#[test]
fn capitals_are_not_looked_for_without_end() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    for at in 0..LISTED {
        fs::write(site.join(at.to_string()), "").unwrap();
    }
    let (old, upper) = (site.join("notes.txt"), site.join("NOTES.txt"));
    if !upper.exists() {
        // As on a server that takes both names for the same.
        fs::write(&upper, "").unwrap();
        window.files().at_each_step(move |step| {
            if step == Step::LookAgain {
                fs::remove_file(&upper).unwrap();
            }
            Ok(())
        });
    }
    let refused = window.refused(rename(&old, "NOTES.txt"));
    let expected = "web1: site has too many entries to look for a name in capitals.";
    assert_eq!(refused, expected);
    assert!(old.exists());
    window.close();
}

/// To quit takes until the server has answered, so that no tab is left at a name
/// that is gone. A connection that ended holds nobody up.
#[test]
fn quitting_waits_for_a_rename() {
    let Some(setup) = Setup::new() else { return };
    let (site, mut window) = setup.site();
    window.open(&[&site.join("logs/a.txt")]);
    let tab = window.tab("a.txt");
    let gate = Gate::at(&window, Step::Change);
    window.request(rename(site.join("logs"), "archive"));
    gate.reached(&mut window);
    window.act(Action::FinishQuit);
    window.until("does not wait", |window| {
        window.message() == "Waiting for the rename of logs to finish before quitting"
    });
    for _ in 0..50 {
        window.local.poll_background();
        assert!(!window.local.quit_ready);
        thread::sleep(Duration::from_millis(1));
    }
    drop(gate);
    window.until("does not quit", |window| window.local.quit_ready);
    assert_eq!(window.path_of(tab), site.join("archive/a.txt"));
    window.close();

    let mut window = setup.window();
    window.open_folder(&web1(), &site);
    let cut = window.files();
    window.files().at_each_step(move |step| {
        if step == Step::Change {
            cut.cut();
        }
        Ok(())
    });
    window.request(rename(site.join("archive"), "logs"));
    window.lost();
    window.act(Action::FinishQuit);
    window.until("does not quit", |window| window.local.quit_ready);
    window.close();
}
