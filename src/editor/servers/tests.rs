//! A window with a real server.

use super::*;
use crate::{
    editor::{
        search::{Operation, SearchRequest},
        shared::{
            DeleteRequest, EntryKind, EntryRequest, MoveRequest, PlacementRequest, Shared, identify,
        },
        tests::{contents, coordinator},
    },
    picker,
    recovery::{
        Options,
        catalog::{
            Placement,
            registry::{Change, CloseBatch, PlaceTo},
        },
        profile::transact,
    },
    search::Query,
    ssh::{
        address::{self, Kind},
        files::tests::Remote,
        test_server::config,
    },
    test_support::deadline,
};
use std::{fs, os::unix::fs::PermissionsExt, sync::mpsc::Receiver};

/// A window of its own on a profile, and a server that it can use.
pub(in crate::editor) struct Window {
    pub local: Coordinator,
    inbox: Receiver<Event>,
    connections: Connections,
}

pub(in crate::editor) struct Setup {
    pub remote: Remote,
    /// Logins that the test did not cause.
    logins: usize,
    profile: tempfile::TempDir,
}

fn web1() -> Server {
    Server::picked("web1", Kind::Target)
}

/// What the dialog does with this path once it is logged in.
fn found(hold: Hold, path: &Path) -> io::Result<Action> {
    let request = picker::Request {
        generation: 0,
        place: picker::Place::server(hold.clone()),
        operation: picker::Operation::LogIn(Some(path.to_owned())),
    };
    match picker::read(&request, &Cancellation::default())? {
        picker::Outcome::Remote(path, leads_to) => Ok(Action::OpenOnServer(hold, path, leads_to)),
        _ => panic!("another answer"),
    }
}

impl Setup {
    pub fn new() -> Option<Self> {
        Some(Self::with(Remote::new()?))
    }

    fn with(remote: Remote) -> Self {
        Self {
            logins: remote.server.logins(),
            remote,
            profile: tempfile::tempdir().unwrap(),
        }
    }

    fn options(&self) -> Options {
        Options {
            root: self.profile.path().join("state"),
            ..Options::default()
        }
    }

    /// Open this file in a window of this setup, and wait for its text.
    pub fn open(&self, local: &mut Coordinator, path: &Path) {
        let hold = local.servers.connections.as_ref().unwrap().hold(&web1());
        hold.logged_in();
        local.action(found(hold, path).unwrap()).unwrap();
        let until = deadline();
        while local.tab.screen.path.as_deref() != Some(path) || local.tab.screen.loading {
            assert!(Instant::now() < until, "{}", local.tab.screen.message);
            local.poll_background();
            thread::sleep(Duration::from_millis(1));
        }
    }

    pub fn window(&self) -> Window {
        let connections = Connections::new(self.remote.ssh.clone());
        let known = self.remote.fixture.home.join("known");
        let target = |name: &str| self.remote.server.target(name, &known);
        connections.configure(&config([target("web1"), target("web2")]));
        let options = OpenOptions {
            working_directory: None,
            ..OpenOptions::default()
        };
        let shared = Shared::new(self.options()).unwrap();
        let mut local = coordinator(OpenOptions {
            working_directory: Some(shared.work().to_owned()),
            ..options
        });
        let (events, inbox) = mpsc::sync_channel(256);
        local.events = events;
        local.shared = Some(shared);
        local.servers = Servers::new(Some(connections.clone()));
        local.start_file_monitor().unwrap();
        local.attach_startup(false, None).unwrap();
        Window {
            local,
            inbox,
            connections,
        }
    }

    /// How many connections the window has.
    fn connections(&self) -> usize {
        // One is the test's own.
        self.remote.server.connections() - 1
    }

    /// How often this test logged in.
    fn logins(&self) -> usize {
        self.remote.server.logins() - self.logins
    }
}

impl Window {
    #[track_caller]
    fn until(&mut self, what: &str, mut is_done: impl FnMut(&mut Self) -> bool) {
        let until = deadline();
        while !is_done(self) {
            let message = &self.local.tab.screen.message;
            assert!(Instant::now() < until, "{what}: {message}");
            self.local.poll_background();
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn act(&mut self, action: Action) {
        if let Err(error) = self.local.action(action) {
            self.local.report_failure(Subject::Session, &error);
        }
    }

    /// Open files as the dialog does, one after another, and wait until that has
    /// ended.
    #[track_caller]
    fn open(&mut self, paths: &[&Path]) {
        self.open_on(&web1(), paths);
    }

    #[track_caller]
    fn open_on(&mut self, server: &Server, paths: &[&Path]) {
        for path in paths {
            let hold = self.connections.hold(server);
            hold.logged_in();
            self.act(found(hold, path).unwrap());
            self.settled();
        }
    }

    /// Start with these files of web1.
    #[track_caller]
    fn launch(&mut self, paths: &[&Path]) {
        let files = OnServer {
            address: address::parse("ssh://web1/x".as_ref()).unwrap(),
            paths: paths.iter().map(|path| path.to_path_buf()).collect(),
        };
        self.local.start_on_server(files).unwrap();
    }

    #[track_caller]
    fn settled(&mut self) {
        self.until("nothing settled", |window| {
            let local = &window.local;
            local.servers.looks.is_empty()
                && local.servers.downloads.is_empty()
                && local.opening.is_none()
                && !local.tab.screen.loading
        });
    }

    #[track_caller]
    fn save(&mut self, path: Option<&Path>) {
        self.act(Action::Save(path.map(Path::to_owned)));
        self.until("not saved", |window| {
            window.local.saving.is_none() && window.local.saves.is_empty()
        });
    }

    fn insert(&mut self, text: &str) {
        self.local.action(Action::Insert(text.into())).unwrap();
    }

    fn text(&mut self) -> String {
        contents(&mut self.local)
    }

    fn message(&self) -> &str {
        &self.local.tab.screen.message
    }

    fn session(&self) -> Id {
        self.local.session_scope().unwrap()
    }

    /// The names of the tabs in the session on screen.
    fn tabs(&self) -> Vec<String> {
        let scope = self.local.session_scope();
        let tabs = self.local.tabs.iter().filter(|tab| tab.scope == scope);
        tabs.map(|tab| tab.label.to_string()).collect()
    }

    fn tab(&self, label: &str) -> TabId {
        let scope = self.local.session_scope();
        let mut tabs = self.local.tabs.iter();
        let tab = tabs.find(|tab| tab.scope == scope && &*tab.label == label);
        tab.unwrap().id
    }

    /// How many sessions there are.
    fn sessions(&self) -> usize {
        let profile = self.local.shared.as_ref().unwrap().profile();
        let page = profile.call(|registry| registry.page(None)).unwrap();
        page.len()
    }

    /// What the window was told since the last time.
    fn told(&self) -> Vec<String> {
        let texts = self.inbox.try_iter().filter_map(|event| match event {
            Event::Notice(text)
            | Event::Failure(text)
            | Event::OpenFailed(text)
            | Event::Exported(text)
            | Event::TabOpenFailed(_, text) => Some(text),
            _ => None,
        });
        texts.collect()
    }

    fn close(self) {
        self.local.close();
    }
}

/// C1, C2 and C14: a file of a server opens in a session of its own, is edited
/// and saved there, and what comes after it uses the same session and login.
#[test]
fn a_file_of_a_server_opens_and_is_saved_there() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let other = setup.remote.write("other.txt", b"two\n");
    fs::set_permissions(&notes, fs::Permissions::from_mode(0o640)).unwrap();
    let mut window = setup.window();
    let first = window.session();
    window.open(&[&notes]);
    assert_eq!(window.told(), [""; 0]);
    assert_eq!(
        window.message(),
        "Opened notes.txt in a new Session on web1"
    );
    assert_eq!(window.text(), "one\n");
    assert_ne!(window.session(), first);
    assert_eq!(window.sessions(), 2);
    assert!(window.local.session_server().unwrap().is_same(&web1()));

    window.insert("more ");
    window.save(None);
    assert_eq!(window.message(), "Saved notes.txt to web1");
    assert_eq!(fs::read(&notes).unwrap(), b"more one\n");
    let mode = fs::metadata(&notes).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o640);

    window.open(&[&other]);
    assert_eq!(window.message(), "Opened other.txt from web1");
    assert_eq!(window.tabs(), ["notes.txt", "other.txt"]);
    // The first one is there already, also by another path to it.
    let link = setup.remote.path("link");
    std::os::unix::fs::symlink("notes.txt", &link).unwrap();
    for path in [&notes, &link] {
        window.act(Action::CycleTab(false));
        window.open(&[path]);
        assert_eq!(window.tabs(), ["notes.txt", "other.txt"]);
        assert_eq!(window.text(), "more one\n");
    }
    assert_eq!(window.sessions(), 2);
    assert_eq!(setup.logins(), 1);
    assert_eq!(setup.remote.names(), ["link", "notes.txt", "other.txt"]);
    window.close();
}

/// C2: from a session on one server, a file on another one opens in a new
/// session there.
#[test]
fn a_file_on_another_server_opens_in_a_session_of_its_own() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    let first = window.session();
    let web2 = Server::picked("web2", Kind::Target);
    for sessions in [3, 4] {
        window.open_on(&web2, &[&notes]);
        let expected = "Opened notes.txt in a new Session on web2";
        assert_eq!(window.message(), expected);
        assert_eq!(window.tabs(), ["notes.txt"]);
        assert_eq!(window.sessions(), sessions);
        window.act(Action::SelectSession(first));
    }
    assert_eq!(setup.logins(), 2);
    window.close();
}

/// C2: nothing is left of what did not open.
#[test]
fn a_file_that_does_not_open_leaves_no_session() {
    let Some(setup) = Setup::new() else { return };
    let missing = setup.remote.path("missing");
    let binary = setup.remote.write("binary", &[0, 159, 146, 150]);
    let folder = setup.remote.path("folder");
    fs::create_dir(&folder).unwrap();
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    let first = window.session();
    window.open(&[&binary]);
    let told = window.told();
    let expected = "Open binary on web1: Cannot open binary file";
    assert!(told.len() == 1 && told[0].starts_with(expected), "{told:?}");
    assert_eq!((window.session(), window.sessions()), (first, 1));
    // Nobody needs the login any more.
    window.until("still connected", |_| setup.connections() == 0);

    // At launch one of several is enough for a session.
    for (paths, expected) in [
        (vec![&*missing], "Open missing on web1: No such file"),
        (
            vec![&folder],
            "Open folder on web1: Cannot open this file type",
        ),
        (
            vec![&binary],
            "Open binary on web1: Cannot open binary file",
        ),
    ] {
        window.launch(&paths);
        assert_eq!(window.sessions(), 2);
        window.settled();
        let told = window.told();
        assert!(told.len() == 1 && told[0].starts_with(expected), "{told:?}");
        assert_eq!(window.sessions(), 1);
        window.until("still connected", |_| setup.connections() == 0);
    }
    window.launch(&[&missing, &binary, &notes]);
    window.settled();
    window.until("not the next", |window| window.tabs() == ["notes.txt"]);
    assert_eq!(window.text(), "one\n");
    assert_eq!(window.told().len(), 2);
    let second = window.session();
    window.open(&[&binary]);
    assert_eq!(window.tabs(), ["notes.txt"]);
    assert_eq!((window.session(), window.sessions()), (second, 2));
    window.close();
}

/// C2: a login that fails or is cancelled leaves no session either.
#[test]
fn a_login_that_fails_leaves_no_session() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    // Its key was replaced, so ssh refuses it.
    setup.remote.server.replace_host_key();
    window.launch(&[&notes]);
    window.settled();
    let told = window.told();
    let expected = "so ssh refused to connect.";
    assert!(told.len() == 1 && told[0].ends_with(expected), "{told:?}");
    assert_eq!(window.sessions(), 1);
    window.until("still used", |window| !window.local.servers.are_used());
    window.close();
}

/// A login at launch takes its time, and the user goes on meanwhile. The files
/// come where they belong, and take nothing away from the user.
#[test]
fn files_that_come_late_do_not_disturb() {
    let Some(setup) = Setup::new() else { return };
    let one = setup.remote.write("one.txt", b"one\n");
    let two = setup.remote.write("two.txt", b"two\n");
    let mut window = setup.window();
    let first = window.session();
    // In the session that waits for them.
    window.launch(&[&one, &two]);
    let made = window.session();
    window.act(Action::New);
    window.insert("mine");
    window.settled();
    assert_eq!(window.text(), "mine");
    assert_eq!(window.tabs(), ["Untitled 2", "one.txt", "two.txt"]);
    assert_eq!(window.told(), ["one.txt is open in its Session on web1"]);

    // In another session.
    window.launch(&[&one]);
    let waits = window.session();
    window.act(Action::SelectSession(first));
    window.settled();
    assert_eq!((window.session(), window.sessions()), (first, 3));
    assert_eq!(window.told(), ["one.txt is open in its Session on web1"]);
    assert_eq!(window.tabs(), [""; 0]);
    window.act(Action::SelectSession(waits));
    window.until("no text", |window| window.message().starts_with("Opened"));
    assert_eq!(window.text(), "one\n");
    assert_ne!(waits, made);
    window.close();
}

/// A file of a launch that was never looked at stays when the connection is
/// lost and can not be made again.
#[test]
fn a_file_of_a_launch_stays_without_a_connection() {
    let Some(setup) = Setup::new() else { return };
    let one = setup.remote.write("one.txt", b"one\n");
    let two = setup.remote.write("two.txt", b"two\n");
    let mut window = setup.window();
    window.launch(&[&one, &two]);
    window.settled();
    assert_eq!(window.text(), "one\n");
    setup.remote.server.stop_connections();
    window.until("not lost", |window| {
        let state = window.local.servers.state(&web1());
        matches!(state, State::Down(_))
    });
    let told = window.told();
    assert!(told[0].starts_with("Connection to web1 lost"), "{told:?}");
    setup.remote.server.replace_host_key();
    let tab = window.tab("two.txt");
    window.act(Action::Switch(tab));
    window.act(Action::Connect(tab));
    window.settled();
    assert_eq!(window.tabs(), ["one.txt", "two.txt"]);
    assert_eq!(window.local.tab.screen.tab, Some(tab));
    window.close();
}

/// Another window closes the session of a server that this one has in the
/// background.
#[test]
fn a_session_that_another_window_closes_ends_the_connection() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    let first = window.session();
    window.open(&[&notes]);
    let there = window.session();
    window.act(Action::SelectSession(first));
    window.settled();
    assert_eq!(setup.connections(), 1);
    let profile = window.local.shared.as_ref().unwrap().profile();
    let closed = profile.call(move |registry| {
        let survey = registry.close_survey(there)?;
        assert!(survey.viewers.is_empty() && survey.blockers.is_empty());
        let change = Change::Close(CloseBatch {
            session: (survey.session.id, survey.session.membership),
            viewers: Vec::new(),
            tabs: survey.tabs.iter().map(|tab| (tab.into(), None)).collect(),
            destination: None,
            checkpoints: Vec::new(),
        });
        transact(registry, change).map(drop)
    });
    closed.unwrap();
    window.until("still connected", |_| setup.connections() == 0);
    assert_eq!(window.told(), [""; 0]);
    window.close();
}

/// The dialog has logged in, and the window did not see that. The end of the
/// connection is told nevertheless.
#[test]
fn the_end_of_a_login_of_the_dialog_is_told() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    let hold = window.connections.hold(&web1());
    hold.logged_in();
    window.local.poll_background();
    window.act(found(hold, &notes).unwrap());
    window.settled();
    assert_eq!(window.told(), [""; 0]);
    setup.remote.server.stop_connections();
    let mut told = Vec::new();
    window.until("nothing told", |window| {
        told.extend(window.told());
        !told.is_empty()
    });
    assert!(told[0].starts_with("Connection to web1 lost"), "{told:?}");
    window.close();
}

/// Until stage 11: a session on a server that comes back is not connected until
/// the user wants that.
#[test]
fn a_session_that_comes_back_waits_for_the_user() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    let session = window.session();
    window.close();

    let mut window = setup.window();
    window.act(Action::SelectSession(session));
    let shown = window.local.tab.screen.tab.unwrap();
    for _ in 0..50 {
        window.local.poll_background();
    }
    window.local.publish();
    let screen = &window.local.tab.screen;
    let expected = "Not connected to web1. Press Enter to connect.";
    assert_eq!(screen.unconnected, Some(vec![expected.to_owned()]));
    assert_eq!((window.told(), setup.logins()), (Vec::new(), 1));
    window.act(Action::Connect(shown));
    window.settled();
    assert_eq!(window.text(), "one\n");
    window.local.publish();
    assert_eq!(window.local.tab.screen.unconnected, None);
    assert_eq!(setup.logins(), 2);
    window.close();
}

/// Until stage 08: a lost connection is told once, and the next save logs in.
#[test]
fn a_save_connects_again() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.insert("more ");
    setup.remote.server.stop_connections();
    window.until("the loss was not told", |window| {
        !window.local.servers.connected.iter().any(|_| true)
    });
    let told = window.told();
    let is_loss = |text: &String| text.starts_with("Connection to web1 lost: ");
    assert!(told.len() == 1 && told.iter().all(is_loss), "{told:?}");
    assert_eq!(window.text(), "more one\n");
    window.save(None);
    assert_eq!(window.message(), "Saved notes.txt to web1");
    assert_eq!(fs::read(&notes).unwrap(), b"more one\n");
    assert_eq!((window.told(), setup.logins()), (Vec::new(), 2));
    window.close();
}

/// C5: what another program wrote stays, and each choice of the dialog works.
#[test]
fn a_file_that_changed_on_the_server_is_a_conflict() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    let tab = window.local.tab.screen.tab.unwrap();
    window.insert("mine ");
    fs::write(&notes, "theirs\n").unwrap();
    window.save(None);
    assert_eq!(fs::read(&notes).unwrap(), b"theirs\n");
    let message = "notes.txt changed on web1. Your edits are still in this tab.";
    assert_eq!(window.message(), message);
    let conflict = window.inbox.try_iter().find_map(|event| match event {
        Event::Saved(_, SaveResult::Conflict(conflict), _) => Some(conflict),
        _ => None,
    });
    let conflict = conflict.expect("no dialog");

    window.act(Action::OpenSavedVersion(conflict));
    window.settled();
    assert_eq!(window.text(), "theirs\n");
    assert_eq!(window.tabs(), ["notes.txt", "Saved version — notes.txt"]);
    window.act(Action::FocusConflictTab(tab));
    assert_eq!(window.text(), "mine one\n");

    let copy = setup.remote.path("copy.txt");
    window.act(Action::SaveConflictCopy(conflict, copy.clone()));
    window.until("no copy", |window| {
        window.local.saving.is_none() && window.local.saves.is_empty()
    });
    window.settled();
    assert_eq!(fs::read(&copy).unwrap(), b"mine one\n");
    window.until("not loaded again", |window| window.text() == "theirs\n");
    assert_eq!(fs::read(&notes).unwrap(), b"theirs\n");
    assert_eq!(window.told(), [""; 0]);
    window.close();
}

/// C10: Save As in a session on a server saves there, and never over a file.
#[test]
fn save_as_makes_a_file_on_the_server() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let taken = setup.remote.write("taken.txt", b"theirs\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.insert("more ");
    window.save(Some(&taken));
    let message = window.message();
    assert!(message.starts_with("Save failed: "), "{message}");
    assert_eq!(fs::read(&taken).unwrap(), b"theirs\n");
    let copy = setup.remote.path("copy.txt");
    window.save(Some(&copy));
    assert_eq!(window.message(), "Saved copy.txt to web1");
    assert_eq!(window.tabs(), ["copy.txt"]);
    assert_eq!(fs::read(&copy).unwrap(), b"more one\n");
    assert_eq!(fs::read(&notes).unwrap(), b"one\n");

    window.act(Action::New);
    window.insert("new");
    let new = setup.remote.path("new.txt");
    window.save(Some(&new));
    assert_eq!(window.message(), "Saved new.txt to web1");
    window.insert("er");
    window.save(None);
    assert_eq!(fs::read(&new).unwrap(), b"newer");
    assert_eq!(window.tabs(), ["copy.txt", "new.txt"]);
    assert_eq!(window.told(), [""; 0]);
    window.close();
}

/// C10: a copy on this computer changes nothing about the tab.
#[test]
fn save_copy_writes_a_file_here() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.insert("more ");
    let tab = window.local.tab.screen.tab.unwrap();
    let copy = setup.profile.path().join("copy.txt");
    for _ in 0..2 {
        window.act(Action::SaveCopy(tab, copy.clone()));
        window.until("no copy", |window| window.local.export.is_none());
    }
    let path = copy.display();
    assert_eq!(
        window.told(),
        [
            format!("Saved a copy of notes.txt to {path} on this computer"),
            format!("Could not save a copy of notes.txt: {path} already exists"),
        ]
    );
    assert_eq!(fs::read(&copy).unwrap(), b"more one\n");
    assert_eq!(window.local.tab.screen.path.as_deref(), Some(&*notes));
    assert!(window.local.tab.screen.modified);
    assert_eq!(fs::read(&notes).unwrap(), b"one\n");
    window.close();
}

/// C2: Open means this computer, also in a session on a server.
#[test]
fn a_local_file_opens_in_a_new_local_session() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let todo = setup.profile.path().join("todo.txt");
    fs::write(&todo, "todo").unwrap();
    let mut window = setup.window();
    window.open(&[&notes]);
    let on_server = window.session();
    window.act(Action::Open(setup.profile.path().join("missing")));
    assert_eq!((window.session(), window.sessions()), (on_server, 2));
    assert_eq!(window.told().len(), 1);
    window.act(Action::Open(todo.clone()));
    window.settled();
    let message = "Opened todo.txt in a new Session on this computer";
    assert_eq!(window.message(), message);
    assert_eq!(window.text(), "todo");
    assert!(window.local.session_server().is_none());
    assert_eq!(window.sessions(), 3);
    // So does a file that is followed.
    window.act(Action::SelectSession(on_server));
    window.act(Action::Follow(todo));
    assert!(window.local.session_server().is_none());
    assert_eq!(window.tabs(), ["todo.txt"]);
    assert_eq!(window.sessions(), 4);
    window.act(Action::Follow(setup.profile.path().join("missing")));
    assert_eq!(window.sessions(), 4);
    assert_eq!(window.told(), [""; 0]);
    window.close();
}

/// C12: a change on the server is seen in the tab on screen only.
#[test]
fn a_change_on_the_server_reaches_the_tab_on_screen() {
    let Some(setup) = Setup::new() else { return };
    let one = setup.remote.write("one.txt", b"one\n");
    let two = setup.remote.write("two.txt", b"two\n");
    let mut window = setup.window();
    window.open(&[&one]);
    window.open(&[&two]);
    fs::write(&one, "one changed\n").unwrap();
    fs::write(&two, "two changed\n").unwrap();
    let start = Instant::now();
    window.until("not refreshed", |window| window.text() == "two changed\n");
    assert!(start.elapsed() < Duration::from_secs(7));
    assert_eq!(window.message(), "Refreshed from web1");
    let first = window.tab("one.txt");
    let info = window.local.state(first).unwrap().info.as_ref().unwrap();
    assert_eq!(info.len, 4);
    // The server is asked about no other tab.
    let watched = window.local.watched_server_file();
    let watched: Vec<_> = watched.iter().map(|target| target.tab).collect();
    assert_eq!(watched, [window.tab("two.txt")]);
    window.act(Action::Switch(first));
    let start = Instant::now();
    window.until("not refreshed", |window| window.text() == "one changed\n");
    assert!(start.elapsed() < Duration::from_secs(3));
    // Edits stay.
    window.insert("mine ");
    fs::write(&one, "theirs\n").unwrap();
    let warning = "Changed on web1; local edits preserved";
    window.until("no warning", |window| window.message() == warning);
    assert_eq!(window.text(), "mine one changed\n");
    window.close();
}

/// C16: Replace All changes the files of a server like any others, also one
/// that is not loaded.
#[test]
fn replace_all_changes_the_files_of_a_server() {
    let Some(setup) = Setup::new() else { return };
    let paths = ["a.txt", "b.txt", "c.txt"].map(|name| setup.remote.write(name, b"one two one\n"));
    let mut window = setup.window();
    window.open(&[&paths[0], &paths[1], &paths[2]]);
    window.close();
    let mut window = setup.window();
    window.act(Action::SelectSession(window.other_session()));
    window.connect();
    for operation in [Operation::First, Operation::ReplaceAll] {
        window.act(Action::Search(SearchRequest {
            replacement_scope: None,
            navigation: None,
            query: Query {
                literal: "one".into(),
                ..Query::default()
            },
            replacement: "1".into(),
            all: true,
            operation,
            browse: true,
            expected: None,
            folder: None,
            count: None,
        }));
        window.until("it did not end", |window| !window.local.search.busy());
    }
    assert_eq!(window.local.search.status.changed, 3);
    for (name, path) in ["a.txt", "b.txt", "c.txt"].iter().zip(&paths) {
        window.act(Action::Switch(window.tab(name)));
        window.settled();
        assert_eq!(window.text(), "1 two 1\n");
        window.save(None);
        assert_eq!(fs::read(path).unwrap(), b"1 two 1\n");
    }
    window.close();
}

/// C13: a tab moves only to a session on the computer that has its file.
#[test]
fn tabs_move_between_sessions_of_one_server() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let other = setup.remote.write("other.txt", b"two\n");
    let third = setup.remote.write("third.txt", b"three\n");
    let todo = setup.profile.path().join("todo.txt");
    fs::write(&todo, "todo\n").unwrap();
    let mut window = setup.window();
    let user = crate::ssh::test_server::user();
    let with_user = format!("ssh://{user}@web1/");
    let with_user = address::parse(with_user.as_ref()).unwrap();
    let with_user = with_user.server(Kind::Target);
    let local = window.session();
    window.open(&[&other]);
    let second = window.session();
    window.act(Action::SelectSession(local));
    window.open_on(&with_user, &[&third]);
    let named = window.session();
    window.act(Action::SelectSession(local));
    window.open(&[&notes]);
    let first = window.session();
    window.act(Action::New);
    window.insert("draft");
    window.act(Action::SelectSession(local));
    window.act(Action::Open(todo));
    window.settled();
    assert_eq!(
        (window.tabs(), window.sessions()),
        (vec!["todo.txt".into()], 4)
    );

    // Nothing moves when one of the tabs may not.
    let refused = "todo.txt is on this computer and cannot move to a Session on web1";
    assert_eq!(window.move_to(first, &["todo.txt"]), refused);
    window.act(Action::SelectSession(first));
    assert_eq!(window.tabs(), ["notes.txt", "Untitled 2"]);
    let refused = "notes.txt is on web1 and can only move to a Session on web1";
    for to in [local, named] {
        for tabs in [&["notes.txt"][..], &["notes.txt", "Untitled 2"]] {
            assert_eq!(window.move_to(to, tabs), refused);
        }
        let group = window.group(&["notes.txt", "Untitled 2"]);
        assert_eq!(window.move_group_to(to, group), refused);
        window.place(&["notes.txt", "Untitled 2"], PlaceTo::Ungrouped);
    }
    assert_eq!(window.tabs(), ["notes.txt", "Untitled 2"]);
    window.act(Action::SelectSession(named));
    let refused =
        format!("third.txt is on {user}@web1 and can only move to a Session on {user}@web1");
    assert_eq!(window.move_to(first, &["third.txt"]), refused);

    // To the other session on the same server everything moves, with its edits.
    window.act(Action::SelectSession(first));
    window.act(Action::Switch(window.tab("notes.txt")));
    window.insert("more ");
    assert_eq!(window.move_to(second, &["notes.txt"]), "");
    window.act(Action::SelectSession(second));
    assert_eq!(window.tabs(), ["other.txt", "notes.txt"]);
    window.act(Action::Switch(window.tab("notes.txt")));
    window.settled();
    assert_eq!(window.text(), "more one\n");
    window.save(None);
    assert_eq!(window.message(), "Saved notes.txt to web1");
    assert_eq!(fs::read(&notes).unwrap(), b"more one\n");
    // An untitled tab goes anywhere.
    window.act(Action::SelectSession(first));
    assert_eq!(window.move_to(local, &["Untitled 2"]), "");
    window.act(Action::SelectSession(local));
    assert_eq!(window.tabs(), ["todo.txt", "Untitled 2"]);
    assert_eq!(window.move_to(first, &["Untitled 2"]), "");
    // And a whole group, to a session on its server.
    window.act(Action::SelectSession(second));
    let group = window.group(&["other.txt", "notes.txt"]);
    assert_eq!(window.move_group_to(first, group), "");
    window.act(Action::SelectSession(first));
    assert_eq!(window.tabs(), ["other.txt", "notes.txt", "Untitled 2"]);
    // What was untitled is saved where it is now.
    let draft = setup.remote.path("draft.txt");
    window.act(Action::Switch(window.tab("Untitled 2")));
    window.save(Some(&draft));
    assert_eq!(window.message(), "Saved draft.txt to web1");
    assert_eq!(fs::read(&draft).unwrap(), b"draft");
    window.close();
}

/// C13: an address over HTTP moves to a session on a server and back, by itself
/// and with its group. Another window cannot move it.
#[test]
fn an_address_moves_to_a_session_on_a_server() {
    use crate::remote::{Policy, Request, Url, test_server};
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let route = test_server::Route::ok("/page.txt", None, b"page\n");
    let pages = test_server::Server::http(vec![route]);
    let mut window = setup.window();
    let local = window.session();
    window.open(&[&notes]);
    let on_server = window.session();
    window.act(Action::SelectSession(local));
    window.act(Action::OpenUrl(Box::new(Request {
        url: Url::parse(&pages.url("127.0.0.1", "/page.txt")).unwrap(),
        policy: Arc::new(Policy {
            enabled: true,
            http: true,
            domains: vec!["127.0.0.1".into()],
            ..Policy::default()
        }),
        env_proxy: false,
        validators: Default::default(),
    })));
    window.until("not downloaded", |window| {
        let stream = window.local.tab.screen.stream.as_ref();
        stream.is_some_and(|stream| stream.stopped)
    });
    let mut other = setup.window();
    other.act(Action::SelectSession(local));
    let theirs = other.tabs();
    let refused = "Cannot move a live stream";
    assert_eq!(other.move_to(on_server, &[&theirs[0]]), refused);
    other.close();

    let group = window.group(&["page.txt"]);
    assert_eq!(window.move_group_to(on_server, group), "");
    window.act(Action::SelectSession(on_server));
    assert_eq!(window.tabs(), ["page.txt", "notes.txt"]);
    window.place(&["page.txt"], PlaceTo::Ungrouped);
    assert_eq!(window.move_to(local, &["page.txt"]), "");
    window.act(Action::SelectSession(local));
    assert_eq!(window.move_to(on_server, &["page.txt"]), "");
    window.act(Action::SelectSession(on_server));
    let page = window.tab("page.txt");
    window.act(Action::Switch(page));
    let saved = setup.remote.path("saved.txt");
    window.told();
    window.act(Action::SaveRemoteCopy(page, saved.clone()));
    window.until("not saved", |window| window.local.export.is_none());
    assert_eq!(window.told(), ["Saved saved.txt to web1"]);
    assert_eq!(window.message(), "Opening saved.txt from web1…");
    window.settled();
    assert_eq!(window.message(), "Saved saved.txt to web1");
    assert_eq!(window.text(), "page\n");
    assert_eq!(fs::read(&saved).unwrap(), b"page\n");
    window.close();
}

/// C14: an Instance has one connection to a server, which ends with the last
/// session there.
#[test]
fn the_last_session_ends_the_connection() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    let first = window.session();
    window.act(Action::NewSession("here".into()));
    window.open(&[&notes]);
    let second = window.session();
    assert_eq!((setup.logins(), window.sessions()), (1, 4));
    assert_eq!(window.local.servers.holds.len(), 1);
    let connections = || setup.remote.server.connections();
    let before = connections();
    for (session, holds) in [(second, 1), (first, 0)] {
        window.close_session(session);
        window.until("still held", |window| {
            window.local.servers.holds.len() == holds
        });
    }
    let start = Instant::now();
    window.until("still connected", |_| connections() == before - 1);
    assert!(start.elapsed() < Duration::from_secs(5));
    window.close();
}

/// C14: each Instance logs in for itself.
#[test]
fn another_instance_has_its_own_connection() {
    let Some(setup) = Setup::new() else { return };
    let one = setup.remote.write("one.txt", b"one\n");
    let two = setup.remote.write("two.txt", b"two\n");
    let (mut window, mut other) = (setup.window(), setup.window());
    window.open(&[&one]);
    other.open(&[&two]);
    assert_eq!(setup.logins(), 2);
    let connections = setup.remote.server.connections();
    window.close();
    other.until("still connected", |_| {
        setup.remote.server.connections() < connections
    });
    other.insert("more ");
    other.save(None);
    assert_eq!(fs::read(&two).unwrap(), b"more two\n");
    assert_eq!(setup.logins(), 2);
    other.close();
}

impl Window {
    /// The other one of two sessions.
    fn other_session(&self) -> Id {
        let profile = self.local.shared.as_ref().unwrap().profile();
        let sessions = profile.call(|registry| registry.page(None)).unwrap();
        let mut others = sessions.iter().filter(|other| other.id != self.session());
        others.next().unwrap().id
    }

    /// Enter in a tab that is not connected.
    #[track_caller]
    fn connect(&mut self) {
        self.act(Action::Connect(self.local.tab.screen.tab.unwrap()));
        self.settled();
    }

    /// Move these tabs to another session. Returns why they did not.
    fn move_to(&mut self, to: Id, labels: &[&str]) -> String {
        let tabs = labels.iter().map(|label| self.tab(label)).collect();
        self.request_move(to, tabs, None)
    }

    fn move_group_to(&mut self, to: Id, group: Id) -> String {
        self.local.summarize();
        let tabs = self.local.tab.screen.tabs.iter();
        let tabs = tabs.filter(|tab| tab.placement == Placement::Group(group));
        let tabs = tabs.map(|tab| tab.id).collect();
        self.request_move(to, tabs, Some(group))
    }

    fn request_move(&mut self, to: Id, tabs: Vec<TabId>, group: Option<Id>) -> String {
        let profile = self.local.shared.as_ref().unwrap().profile();
        let sessions = profile.call(|registry| registry.page(None)).unwrap();
        let authority = |id| {
            let session = sessions.iter().find(|session| session.id == id).unwrap();
            (id, session.membership)
        };
        let request = MoveRequest {
            source: authority(self.session()),
            destination: authority(to),
            tabs,
            group,
            gate: Arc::default(),
        };
        match self.local.move_tabs(&request) {
            Ok(()) => String::new(),
            Err(error) => error.to_string(),
        }
    }

    fn place(&mut self, labels: &[&str], to: PlaceTo) {
        self.local.summarize();
        let tabs = labels.iter().map(|label| {
            let id = self.tab(label);
            let mut tabs = self.local.tab.screen.tabs.iter();
            (id, tabs.find(|tab| tab.id == id).unwrap().placement)
        });
        let request = PlacementRequest::Place {
            session: self.session(),
            tabs: tabs.collect(),
            to,
            gate: None,
        };
        self.local.action(Action::Placement(request)).unwrap();
        self.local.summarize();
    }

    /// Make a group of these tabs.
    fn group(&mut self, labels: &[&str]) -> Id {
        let to = PlaceTo::NewGroup {
            name: "Docs".into(),
            color: 0,
        };
        self.place(labels, to);
        self.local.tab.screen.groups[0].id
    }

    #[track_caller]
    fn close_session(&mut self, session: Id) {
        self.act(Action::SelectSession(session));
        let tabs: Vec<_> = {
            let tabs = self.local.tabs.iter();
            tabs.filter(|tab| tab.scope == Some(session))
                .map(|tab| tab.id)
                .collect()
        };
        for tab in tabs {
            self.act(Action::RemoveTab(tab));
        }
        self.local.attach_session(None).unwrap();
        self.local.discard_created(session);
        self.local
            .shared
            .as_mut()
            .unwrap()
            .refresh_after_publication();
    }
}

/// A server that does not answer holds up no save on this computer.
#[test]
fn a_save_here_does_not_wait_for_a_server() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let here = setup.profile.path().join("here.txt");
    fs::write(&here, "here").unwrap();
    let mut window = setup.window();
    window.open(&[&notes]);
    window.insert("more ");
    let files = window.connections.hold(&web1()).files().unwrap();
    let gate = Arc::new(Mutex::new(()));
    let held = gate.clone();
    files.at_each_step(move |_| {
        drop(held.lock().unwrap());
        Ok(())
    });
    let closed = gate.lock().unwrap();
    window.act(Action::Save(None));
    window.act(Action::Open(here.clone()));
    window.settled();
    window.insert("still ");
    window.act(Action::Save(None));
    let is_saved = |_: &mut Window| fs::read(&here).unwrap() == b"still here";
    window.until("the local save waits", is_saved);
    assert_eq!(fs::read(&notes).unwrap(), b"one\n");
    drop(closed);
    window.until("not saved", |window| {
        window.local.saving.is_none() && window.local.saves.is_empty()
    });
    assert_eq!(fs::read(&notes).unwrap(), b"more one\n");
    window.close();
}

/// A file of a server can have the path of one on this computer. What the user
/// does to that one is not about its tab.
#[test]
fn a_file_here_with_the_same_path_is_another_one() {
    let Some(setup) = Setup::new() else { return };
    let folder = setup.remote.path("site");
    fs::create_dir(&folder).unwrap();
    let notes = setup.remote.write("site/notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.insert("mine ");
    // Once in the window that has the tab, and once in another one.
    let mut other = setup.window();
    let mut far = (window.session(), window.tab("notes.txt"));
    let mut name = "notes.txt";
    let path_of = |window: &Window, tab| {
        let tab = window.local.tabs.with_id(tab).unwrap();
        window.local.file_on_server(tab).unwrap().1.to_owned()
    };
    for to in ["renamed.txt", "again.txt"] {
        let window = if name == "notes.txt" {
            &mut window
        } else {
            &mut other
        };
        window.act(Action::OpenFolder(folder.clone()));
        window.act(Action::FolderEntry(EntryRequest {
            id: 1,
            kind: EntryKind::Rename {
                from: folder.join(name),
                name: to.into(),
            },
            location: None,
        }));
        window.until("not renamed", |_| folder.join(to).exists());
        assert!(!folder.join(name).exists());
        name = to;
    }
    // Nothing is unsaved here, so nothing is asked.
    fs::write(&notes, "one\n").unwrap();
    for window in [&mut window, &mut other] {
        fs::create_dir_all(&folder).unwrap();
        fs::write(&notes, "one\n").unwrap();
        window.act(Action::FolderDelete(DeleteRequest {
            id: 1,
            path: folder.clone(),
            root: setup.remote.path(""),
            identity: identify(&folder).unwrap(),
            confirmed: None,
        }));
        window.until("not deleted", |_| !folder.exists());
        window.settled();
    }
    assert_eq!(path_of(&window, far.1), notes);
    window.act(Action::SelectSession(far.0));
    window.settled();
    assert_eq!(window.text(), "mine one\n");
    assert_eq!(window.tabs(), ["notes.txt"]);
    other.act(Action::SelectSession(far.0));
    far.1 = other.tab("notes.txt");
    assert_eq!(path_of(&other, far.1), notes);
    other.close();
    window.close();
}

/// Closing the tab of a file that is still being read stops that.
#[test]
fn closing_a_tab_that_loads_cancels_it() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    let first = window.session();
    let hold = window.connections.hold(&web1());
    let files = hold.logged_in();
    let gate = Arc::new(Mutex::new(()));
    let held = gate.clone();
    files.at_each_step(move |_| {
        drop(held.lock().unwrap());
        Ok(())
    });
    for escape in [false, true] {
        let open = found(hold.clone(), &notes).unwrap();
        let closed = gate.lock().unwrap();
        window.act(open);
        window.until("no tab", |window| {
            window.message() == "Opening notes.txt from web1…"
        });
        assert_ne!(window.session(), first);
        let tab = window.local.tab.screen.tab.unwrap();
        window.act(if escape {
            Action::CancelOpen(tab)
        } else {
            Action::RemoveTab(tab)
        });
        window.until("the session stays", |window| window.session() == first);
        assert_eq!(window.sessions(), 1);
        drop(closed);
        window.settled();
        assert_eq!(window.told(), [""; 0]);
    }
    window.close();
}

#[test]
fn the_amount_that_is_here_has_one_decimal() {
    let mib = 1 << 20;
    for (done, total, expected) in [
        (13_002_343, 200 * mib, "12.4 of 200 MiB"),
        (0, 3 * mib / 2, "0.0 of 1.5 MiB"),
        (512, 700_000, "0.5 of 684 KiB"),
        (0, 1, "0.0 of 0.1 KiB"),
    ] {
        assert_eq!(amount(done, total), expected);
    }
}
