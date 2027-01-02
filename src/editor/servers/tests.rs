//! A window with a real server.

use super::*;
use crate::{
    editor::{
        search::{Operation, SearchRequest},
        shared::{
            CloseChoice, CloseCommand, CloseSummary, Confirmed, DeleteRequest, EntryKind,
            EntryRequest, MoveRequest, PlacementRequest, Shared, identify,
        },
        tests::{contents, coordinator_with_profile},
    },
    picker,
    recovery::{
        Options,
        catalog::{
            Placement,
            registry::{Approved, Change, CloseBatch, PlaceTo},
        },
        profile::transact,
    },
    search::Query,
    ssh::{
        address::{self, Kind},
        connections::News,
        files::{Step, tests::Remote},
        test_server::config,
    },
    test_support::deadline,
};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::Receiver,
    },
};

mod copies;
mod crashed;
mod entries;
mod exports;
mod given_up;
mod kept;
mod removals;
mod save_all;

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
    found_for(hold, picker::Goal::Open(path.to_owned()))
}

fn found_for(hold: Hold, goal: picker::Goal) -> io::Result<Action> {
    let request = picker::Request {
        generation: 0,
        place: picker::Place::server(hold.clone()),
        operation: picker::Operation::LogIn(goal),
    };
    match picker::read(&request, &Cancellation::default())? {
        picker::Outcome::Remote(path, leads_to) => Ok(Action::OpenOnServer(hold, path, leads_to)),
        picker::Outcome::Folder(path) => Ok(Action::OpenFolderOnServer(hold, path)),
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
        self.window_with(OpenOptions::default())
    }

    fn window_with(&self, options: OpenOptions) -> Window {
        self.window_on(options, self.options())
    }

    /// A window with another storage in the profile.
    fn window_of(&self, storage: Options) -> Window {
        self.window_on(OpenOptions::default(), storage)
    }

    fn window_on(&self, options: OpenOptions, storage: Options) -> Window {
        let connections = Connections::new(self.remote.ssh.clone());
        let known = self.remote.fixture.home.join("known");
        let target = |name: &str| self.remote.server.target(name, &known);
        connections.configure(&config([target("web1"), target("web2")]));
        let shared = Shared::new(storage).unwrap();
        let options = OpenOptions {
            working_directory: Some(shared.work().to_owned()),
            ..options
        };
        let mut local = coordinator_with_profile(options, Some(&self.options().root));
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
    /// Open `page.txt`, which has the text `page`, over HTTP. The pages are there
    /// as long as what this returns.
    fn open_page(&mut self) -> crate::remote::test_server::Server {
        use crate::remote::{Policy, Request, Url, test_server};
        let route = test_server::Route::ok("/page.txt", None, b"page\n");
        let pages = test_server::Server::http(vec![route]);
        self.act(Action::OpenUrl(Box::new(Request {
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
        self.until("not downloaded", |window| {
            let stream = window.local.tab.screen.stream.as_ref();
            stream.is_some_and(|stream| stream.stopped)
        });
        pages
    }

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
            no_folder: (paths.len() > 1).then_some("not with files"),
            follows: false,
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
            | Event::Outcome(text)
            | Event::Failure(text)
            | Event::OpenFailed(text)
            | Event::Exported(text)
            | Event::TabOpenFailed(_, text) => Some(text),
            _ => None,
        });
        let mut texts: Vec<_> = texts.collect();
        texts.extend(std::iter::from_fn(|| self.connections.news()).filter_map(
            |news| match news {
                News::Told(text) => Some(text),
                _ => None,
            },
        ));
        texts
    }

    /// The server goes away for a while, and ede notices it.
    #[track_caller]
    fn lose(&mut self, setup: &Setup) {
        setup.remote.server.go();
        self.until("not lost", |window| {
            matches!(
                window.away(),
                Some(Away::Reconnecting { next: Some(_), .. })
            )
        });
    }

    fn away(&self) -> Option<Away> {
        self.connections.away(&web1())
    }

    /// The server is back, and ede tries at once.
    #[track_caller]
    fn come_back(&mut self, setup: &Setup) {
        setup.remote.server.come_back();
        self.until("not back", |window| match window.away() {
            None => true,
            Some(away) => {
                if let Away::Reconnecting {
                    next: Some(next), ..
                } = away
                {
                    window.connections.pass(next);
                }
                false
            }
        });
    }

    /// Ask for a save, and do not wait for it.
    fn ask_to_save(&mut self) {
        self.act(Action::Save(None));
        self.local.poll_background();
    }

    #[track_caller]
    fn saved(&mut self) {
        self.until("not saved", |window| {
            window.local.saving.is_none() && window.local.saves.is_empty()
        });
    }

    /// The tabs whose saves have ended since the last time, with the results.
    fn results(&self) -> Vec<(TabId, SaveResult)> {
        let results = self.inbox.try_iter().filter_map(|event| match event {
            Event::Saved(tab, result, _) => Some((tab, result)),
            _ => None,
        });
        results.collect()
    }

    /// End as after a Quit that has asked everything. What it asked about and nobody
    /// kept is discarded.
    fn close(mut self) {
        let _ = self.local.finish_shared_quit(0);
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
    let pipe = setup.remote.path("pipe");
    nix::unistd::mkfifo(&pipe, nix::sys::stat::Mode::S_IRWXU).unwrap();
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
        (vec![&pipe], "Open pipe on web1: Cannot open this file type"),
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

impl Window {
    /// The names of all sessions but the first one, as the Sessions pane shows
    /// them, each with the folder after it.
    fn rows(&mut self) -> Vec<String> {
        self.act(Action::ListSessions(None));
        self.listed()
    }

    /// The same as of the last listing.
    fn listed(&self) -> Vec<String> {
        let rows = self.inbox.try_iter().filter_map(|event| match event {
            Event::Sessions(rows, _) => Some(rows),
            _ => None,
        });
        let rows = rows.last().unwrap();
        let text = |row: &shared::SessionRow| {
            assert_eq!(row.folder_error, None);
            let folder = row.folder.as_deref().unwrap_or(Path::new("-"));
            format!("{} {}", row.label, folder.display())
        };
        let rows = rows.iter().filter(|row| !row.default);
        rows.map(text).collect()
    }

    fn row(&self) -> shared::SessionRow {
        self.local.session_row().unwrap()
    }

    #[track_caller]
    fn open_folder(&mut self, server: &Server, path: &Path) {
        let hold = self.connections.hold(server);
        hold.logged_in();
        let goal = picker::Goal::Folder(path.to_owned());
        self.act(found_for(hold, goal).unwrap());
    }
}

/// C1: a folder of a server always opens in a new session, named after it.
#[test]
fn a_folder_of_a_server_opens_in_a_session_of_its_own() {
    let Some(setup) = Setup::new() else { return };
    let site = setup.remote.path("site");
    fs::create_dir(&site).unwrap();
    let notes = setup.remote.write("site/notes.txt", b"one\n");
    let link = setup.remote.path("link");
    std::os::unix::fs::symlink("site", &link).unwrap();
    let mut window = setup.window();
    let web2 = Server::picked("web2", Kind::Target);
    let up = site.join("logs/../../link/.");
    for (server, path, told) in [
        (web1(), &site, "site in a new Session on web1"),
        // The same folder again, from a session on its server.
        (web1(), &site, "site (2) in a new Session on web1"),
        (web2.clone(), &site, "site (3) in a new Session on web2"),
        // As it was typed: only what the text itself says is resolved.
        (web1(), &up, "link in a new Session on web1"),
    ] {
        window.open_folder(&server, path);
        assert_eq!(window.told(), [format!("Opened {told}")]);
        assert_eq!(window.tabs(), [""; 0]);
        let here = window.local.session_server().unwrap();
        assert!(here.has_same_login(&server));
    }
    assert_eq!(window.row().folder.as_deref(), Some(&*link));
    let expected = [
        format!("site @ web1 {}", site.display()),
        format!("site (2) @ web1 {}", site.display()),
        format!("site (3) @ web2 {}", site.display()),
        format!("link @ web1 {}", link.display()),
    ];
    assert_eq!(window.rows(), expected);

    // Without its own name it has that of the folder again.
    let row = window.row();
    for (name, shown) in [("Mine", "Mine @ web1"), ("", "link @ web1")] {
        let expected = window.row().name;
        window.act(Action::RenameSession(row.id, expected, name.into()));
        window.until("not renamed", |window| window.row().label == shown);
    }
    // A file of the server comes into it.
    window.open(&[&notes]);
    assert_eq!(window.message(), "Opened notes.txt from web1");
    assert_eq!(window.tabs(), ["notes.txt"]);
    assert_eq!(window.row().id, row.id);
    assert_eq!(setup.logins(), 2);
    window.close();
}

/// Whether the folder of a session on a server is there is not looked up on
/// this computer: one with the same path here says nothing about it.
#[test]
fn a_session_of_a_missing_folder_can_be_entered() {
    let Some(setup) = Setup::new() else { return };
    let site = setup.remote.path("site");
    fs::create_dir(&site).unwrap();
    let mut window = setup.window();
    let first = window.row();
    window.open_folder(&web1(), &site);
    let there = window.row();
    window.act(Action::SelectSession(first.id));
    assert_eq!(window.row().id, first.id);
    fs::remove_dir(&site).unwrap();
    // Looks at the marks of the rows.
    assert_eq!(window.rows().len(), 1);
    window.act(Action::SelectSession(there.id));
    assert_eq!(window.row().id, there.id);
    window.close();
}

/// C1: a folder that is named at launch opens in a session of its own, and
/// nothing is left of the one that was made before the server was asked.
#[test]
fn a_folder_of_a_server_can_be_named_at_launch() {
    let Some(setup) = Setup::new() else { return };
    let site = setup.remote.path("site");
    fs::create_dir(&site).unwrap();
    let top = Path::new("/");
    let home = setup.remote.files().home(&|| false).unwrap();
    let home_name = folder::base_name(&home);
    for (path, name, root) in [
        (&*site, "site", &*site),
        (Path::new(HOME), &*home_name, &*home),
        (top, "/", top),
    ] {
        let mut window = setup.window();
        window.launch(&[path]);
        window.settled();
        let told = [format!("Opened {name} in a new Session on web1")];
        assert_eq!(window.told(), told);
        assert_eq!(window.row().folder.as_deref(), Some(root));
        assert_eq!(window.rows(), [format!("{name} @ web1 {}", root.display())]);
        let session = window.session();
        window.close_session(session);
        window.close();
    }

    // The Sessions pane that was opened meanwhile lists the new one.
    let mut window = setup.window();
    window.launch(&[&site]);
    window.act(Action::ListSessions(None));
    window.settled();
    assert_eq!(window.listed(), [format!("site @ web1 {}", site.display())]);
    let session = window.session();
    window.close_session(session);
    window.close();

    // One that comes late does not disturb.
    let mut window = setup.window();
    window.launch(&[&site]);
    window.act(Action::New);
    window.insert("text");
    window.settled();
    assert_eq!(window.told(), ["site is open in its Session on web1"]);
    assert_eq!(window.text(), "text");
    let rows = window.rows();
    assert_eq!(rows.len(), 2);
    assert!(rows[1].starts_with("site @ web1 "), "{rows:?}");

    // Not together with files, which only the server can tell apart.
    let notes = setup.remote.write("notes.txt", b"one\n");
    window.launch(&[&notes, &site]);
    window.settled();
    assert_eq!(window.told(), ["Open site on web1: not with files"]);
    assert_eq!(window.tabs(), ["notes.txt"]);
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
    // The dialog about the key says it, and nothing says it again.
    let mut news = std::iter::from_fn(|| window.connections.news());
    assert!(news.any(|news| matches!(news, News::KeyChanged { .. })));
    assert_eq!(window.told(), [""; 0]);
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
    setup.remote.server.replace_host_key();
    window.lose(&setup);
    let told = window.told();
    assert!(told[0].starts_with("Connection to web1 lost"), "{told:?}");
    let tab = window.tab("two.txt");
    window.act(Action::Switch(tab));
    let waits = |text: &'static str| move |window: &mut Window| window.message() == text;
    window.until("does not wait", waits("Waiting for web1…"));
    setup.remote.server.come_back();
    let hold = window.connections.hold(&web1());
    window.connections.pass(hold.next_try());
    window.until(
        "does not need the user",
        waits("Waiting for web1. Use Reconnect."),
    );
    // The user's own login fails too, and says why.
    window.told();
    window.reconnect();
    window.until("not ended", |window| {
        matches!(window.away(), Some(Away::NeedsUser(_)))
    });
    assert_eq!(window.tabs(), ["one.txt", "two.txt"]);
    assert_eq!(window.local.tab.screen.tab, Some(tab));
    assert!(matches!(
        window.connections.news(),
        Some(News::KeyChanged { .. })
    ));
    // ssh knows the new key now.
    let known = setup.remote.fixture.home.join("known");
    setup
        .remote
        .server
        .make_known(&known, &setup.remote.server.host());
    window.reconnect();
    window.settled();
    assert_eq!(window.text(), "two\n");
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
            tabs: survey.tabs.iter().map(Approved::of).collect(),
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

/// Whoever reconnects a session is told when that does not succeed, also while ede
/// goes on trying for another session on that server. That does not connect this
/// one.
#[test]
fn a_reconnect_beside_a_lost_session_ends() {
    let Some(setup) = Setup::new() else { return };
    let one = setup.remote.write("one.txt", b"one\n");
    let two = setup.remote.write("two.txt", b"two\n");
    let mut window = setup.window();
    let here = window.session();
    window.open(&[&one]);
    let first = window.session();
    window.act(Action::SelectSession(here));
    window.open(&[&two]);
    let second = window.session();
    window.close();

    let mut window = setup.window();
    window.act(Action::SelectSession(first));
    window.connect();
    window.lose(&setup);
    window.act(Action::SelectSession(second));
    window.reconnect();
    assert!(window.local.unconnected().unwrap().connects);
    window.until("no end", |window| {
        !window.local.unconnected().unwrap().connects
    });
    let page = window.local.unconnected().unwrap();
    assert!(page.failure[0].contains("Could not reach web1"), "{page:?}");
    window.come_back(&setup);
    window.settled();
    assert!(window.local.unconnected().is_some());
    window.connect();
    assert_eq!(window.text(), "two\n");
    window.close();
}

/// A Reconnect that the user ends with Disconnect says that, and not how an earlier
/// login had ended.
#[test]
fn a_reconnect_tells_how_it_ended_itself() {
    let Some(setup) = Setup::new() else { return };
    let one = setup.remote.write("one.txt", b"one\n");
    let two = setup.remote.write("two.txt", b"two\n");
    let mut window = setup.window();
    let here = window.session();
    window.open(&[&one]);
    let first = window.session();
    window.act(Action::SelectSession(here));
    window.open(&[&two]);
    let second = window.session();
    window.close();

    let mut window = setup.window();
    window.act(Action::SelectSession(first));
    window.connect();
    window.lose(&setup);
    window.connections.hold(&web1()).reconnect();
    window.until("no try failed", |window| {
        window.connections.hold(&web1()).failure().is_some()
    });
    window.come_back(&setup);
    window.connections.hold(&web1()).disconnect();
    window.act(Action::SelectSession(second));
    window.reconnect();
    window.connections.hold(&web1()).disconnect();
    window.until("no end", |window| {
        !window.local.unconnected().unwrap().connects
    });
    let page = window.local.unconnected().unwrap();
    assert_eq!(page.failure, ["disconnected by you"]);
    window.close();
}

/// A session that is closed while it connects is not connected any more, and
/// nothing is said about it.
#[test]
fn a_session_can_be_closed_while_it_connects() {
    let Some(setup) = Setup::new() else { return };
    let one = setup.remote.write("one.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&one]);
    let session = window.session();
    window.close();
    let mut window = setup.window();
    window.act(Action::SelectSession(session));
    window.reconnect();
    window.close_session(session);
    window.until("goes on", |window| {
        window.local.servers.joins.is_empty() && setup.connections() == 0
    });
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

/// C1, C3: a session on a server that comes back is not connected until the user
/// wants that.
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
    for _ in 0..50 {
        window.local.poll_background();
    }
    let page = Unconnected {
        session,
        server: "web1".into(),
        tabs: 1,
        ..Unconnected::default()
    };
    assert_eq!(window.local.unconnected(), Some(page));
    assert_eq!((window.told(), setup.logins()), (Vec::new(), 1));
    window.connect();
    assert_eq!(window.text(), "one\n");
    assert_eq!(window.told(), ["Reconnected Session 1 @ web1"]);
    assert_eq!(setup.logins(), 2);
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
    let message = "notes.txt changed on web1. Your edits are still in this Tab.";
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

/// A server that does not answer holds up only the look at its own file.
#[test]
fn the_look_at_a_file_ends_when_another_tab_is_shown() {
    let Some(setup) = Setup::new() else { return };
    let [one, two] = ["one.txt", "two.txt"].map(|name| setup.remote.write(name, b"one\n"));
    let mut window = setup.window();
    window.open(&[&one]);
    window.open(&[&two]);
    let gate = entries::Gate::at(&window, Step::Watch);
    gate.reached(&mut window);
    let look = |window: &Window| window.local.server_monitor.as_ref().unwrap().cancel.clone();
    let first = look(&window);
    window.until("not looking", |window| {
        window.local.tab.screen.tab.is_some()
    });
    assert!(!first.is_cancelled());
    let tab = window.tab("one.txt");
    window.act(Action::Switch(tab));
    window.until("it goes on", |_| first.is_cancelled());
    drop(gate);
    let changed = |window: &mut Window, text: &str| {
        let start = Instant::now();
        window.until("not refreshed", |window| window.text() == text);
        assert!(start.elapsed() < Duration::from_secs(7));
    };
    fs::write(&one, "changed\n").unwrap();
    changed(&mut window, "changed\n");

    // The same while the file is read again.
    let gate = entries::Gate::at(&window, Step::Read);
    fs::write(&one, "changed again\n").unwrap();
    gate.reached(&mut window);
    let monitor = |window: &Window| window.local.server_monitor.as_ref().unwrap().reads();
    let first = monitor(&window).expect("it is read");
    assert!(!first.is_cancelled());
    window.act(Action::Switch(window.tab("two.txt")));
    window.until("it is read on", |_| first.is_cancelled());
    drop(gate);
    fs::write(&two, "changed too\n").unwrap();
    changed(&mut window, "changed too\n");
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
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    let local = window.session();
    window.open(&[&notes]);
    let on_server = window.session();
    window.act(Action::SelectSession(local));
    let _pages = window.open_page();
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

    /// Reconnect for the session on screen.
    fn reconnect(&mut self) {
        self.act(Action::Reconnect(self.session()));
    }

    /// The same, until its server is there and the tab on screen has loaded.
    #[track_caller]
    fn connect(&mut self) {
        self.reconnect();
        self.until("not connected", |window| {
            window.local.unconnected().is_none()
        });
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

    /// What Close Session has to say about a session.
    #[track_caller]
    fn survey(&mut self, session: Id) -> Arc<CloseSummary> {
        self.inbox.try_iter().for_each(drop);
        self.act(Action::CloseSession(CloseCommand::Survey(session)));
        let mut answer = None;
        self.until("no answer", |window| {
            let mut events = window.inbox.try_iter();
            answer = answer.take().or_else(|| {
                events.find_map(|event| match event {
                    Event::CloseSurvey(summary) => Some(summary),
                    _ => None,
                })
            });
            answer.is_some()
        });
        answer.unwrap()
    }

    #[track_caller]
    fn close_session(&mut self, session: Id) {
        let plan = self.survey(session).plan;
        self.act(Action::CloseSession(CloseCommand::Choose(
            plan,
            CloseChoice::Close,
        )));
        self.has_closed();
    }

    /// The close of a session has nothing more to ask.
    #[track_caller]
    fn has_closed(&mut self) {
        let mut result = None;
        self.until("not closed", |window| {
            let events = window.inbox.try_iter();
            result = result
                .take()
                .or(events.fold(None, |found, event| match event {
                    Event::Closed(_, result) => Some(result),
                    _ => found,
                }));
            result.is_some()
        });
        assert_eq!(result.unwrap().err(), None);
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
            server: None,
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
            entry: Confirmed::Here(identify(&folder).unwrap()),
            confirmed: None,
            cancel: Cancellation::default(),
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

/// C2 (stage 8): without its server the user goes on writing, and nothing is
/// lost when the connection is back.
#[test]
fn a_dropped_connection_changes_nothing_about_a_tab() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one two\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.insert("a ");
    let began = Instant::now();
    window.lose(&setup);
    assert!(began.elapsed() < Duration::from_secs(2));
    assert_eq!(
        window.told(),
        ["Connection to web1 lost: the server closed the connection. Reconnecting…"]
    );
    window.insert("b ");
    assert_eq!(window.text(), "a b one two\n");
    window.act(Action::Command(Command::Undo));
    assert_eq!(window.text(), "a one two\n");
    window.act(Action::Command(Command::Redo));
    window.act(search("two", false));
    window.until("it did not end", |window| !window.local.search.busy());
    let found: Vec<_> = window
        .local
        .search
        .status
        .outcomes
        .iter()
        .map(|it| it.count)
        .collect();
    assert_eq!(found, [1]);
    window.come_back(&setup);
    let told = window.told();
    assert!(
        told.len() == 1 && told[0].starts_with("Reconnected to web1 after "),
        "{told:?}"
    );
    assert_eq!(window.text(), "a b one two\n");
    assert!(window.local.tab.screen.modified);
    for expected in ["a one two\n", "one two\n"] {
        window.act(Action::Command(Command::Undo));
        assert_eq!(window.text(), expected);
    }
    assert!(!window.local.tab.screen.modified);
    assert_eq!(setup.logins(), 2);
    window.close();
}

/// C8 (stage 8): saves wait with the text that they were asked for, and run in
/// that order.
#[test]
fn saves_wait_for_the_server() {
    let Some(setup) = Setup::new() else { return };
    let one = setup.remote.write("one.txt", b"one\n");
    let two = setup.remote.write("two.txt", b"two\n");
    let mut window = setup.window();
    window.open(&[&one, &two]);
    let (first, second) = (window.tab("one.txt"), window.tab("two.txt"));
    window.lose(&setup);
    window.results();
    window.insert("new ");
    window.ask_to_save();
    assert_eq!(window.message(), "Save of two.txt waits for web1");
    window.act(Action::Switch(first));
    window.insert("new ");
    window.ask_to_save();
    assert_eq!(window.message(), "Save of one.txt waits for web1");
    // This is not saved, and the document has to move its texts for it.
    for text in ["a", "b"].repeat(12) {
        window.act(Action::Command(Command::SelectAll));
        window.insert(&text.repeat(64 << 10));
    }
    window.insert("!");
    let later = window.text();
    window.connections.pass(Duration::from_millis(1));
    for _ in 0..20 {
        window.local.poll_background();
    }
    assert_eq!(window.results(), []);
    assert_eq!(fs::read(&one).unwrap(), b"one\n");
    window.told();

    window.come_back(&setup);
    window.saved();
    let expected = [(second, SaveResult::Saved), (first, SaveResult::Saved)];
    assert_eq!(window.results(), expected);
    assert_eq!(fs::read(&one).unwrap(), b"new one\n");
    assert_eq!(fs::read(&two).unwrap(), b"new two\n");
    assert!(window.text() == later);
    assert!(window.local.tab.screen.modified);
    window.save(None);
    assert!(fs::read(&one).unwrap() == later.as_bytes());
    assert!(!window.local.tab.screen.modified);
    window.act(Action::Switch(second));
    assert!(!window.local.tab.screen.modified);
    assert_eq!(setup.remote.names(), ["one.txt", "two.txt"]);
    window.close();
}

/// C8 (stage 8): of two saves of one tab only the newer text is written, and the
/// status line says what a save waits for.
#[test]
fn a_second_save_takes_the_place_of_one_that_waits() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    let tab = window.tab("notes.txt");
    window.lose(&setup);
    window.results();
    let waits = "Save of notes.txt waits for web1";
    for text in ["a ", "b "] {
        window.insert(text);
        window.ask_to_save();
        assert_eq!(window.message(), waits);
        assert_eq!(window.local.saves.len(), 1);
    }
    window.insert("c ");
    // The save goes on waiting while the user has to do something, and says so.
    setup.remote.server.replace_host_key();
    setup.remote.server.come_back();
    let user = format!("{waits}. Use Reconnect.");
    window.until("not told", |window| {
        // The try after the last Save can find the server there already.
        if let Some(Away::Reconnecting {
            next: Some(next), ..
        }) = window.away()
        {
            window.connections.pass(next);
        }
        window.message() == user
    });
    window.act(Action::Disconnect(web1()));
    window.insert("d ");
    window.ask_to_save();
    window.until("not told", |window| window.message() == user);
    assert_eq!(window.text(), "a b c d one\n");
    let known = setup.remote.fixture.home.join("known");
    setup
        .remote
        .server
        .make_known(&known, &setup.remote.server.host());
    window.reconnect();
    window.saved();
    assert_eq!(window.results(), [(tab, SaveResult::Saved)]);
    assert_eq!(fs::read(&notes).unwrap(), b"a b c d one\n");
    assert_eq!(window.message(), "Saved notes.txt to web1");
    window.close();
}

/// C8 (stage 8): what somebody else wrote meanwhile stays.
#[test]
fn a_save_that_waited_can_be_a_conflict() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.lose(&setup);
    window.results();
    window.insert("mine ");
    window.ask_to_save();
    fs::write(&notes, "theirs\n").unwrap();
    window.come_back(&setup);
    window.saved();
    let results = window.results();
    assert!(
        matches!(results[..], [(_, SaveResult::Conflict(_))]),
        "{results:?}"
    );
    assert_eq!(fs::read(&notes).unwrap(), b"theirs\n");
    assert_eq!(window.text(), "mine one\n");
    window.close();
}

/// C5 (stage 8): a server that ends every connection after two seconds gets a
/// save that waits for it.
#[test]
fn a_save_fits_into_a_connection_that_does_not_hold() {
    let served = "(sleep 2; kill $$) >/dev/null 2>&1 &";
    let Some(remote) = Remote::with_home(served) else {
        return;
    };
    let setup = Setup::with(remote);
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    for text in ["a ", "b "] {
        window.until("not lost", |window| window.away().is_some());
        window.insert(text);
        window.ask_to_save();
        assert!(
            window.message().ends_with(" waits for web1"),
            "{}",
            window.message()
        );
        window.saved();
        assert_eq!(window.message(), "Saved notes.txt to web1");
    }
    assert_eq!(fs::read(&notes).unwrap(), b"a b one\n");
    window.close();
}

/// C9 (stage 8): a save that is cut off at any step is done when the connection
/// is back, or was done already. Until then nobody says that it is.
#[test]
fn a_save_that_is_cut_off_goes_on() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    let hold = window.connections.hold(&web1());
    let mut expected = "one\n".to_owned();
    for at in [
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
    ] {
        window.results();
        let files = hold.files().unwrap();
        let cut = files.clone();
        files.at_each_step(move |step| {
            if step == at {
                cut.cut();
            }
            Ok(())
        });
        window.insert("x ");
        expected.insert_str(0, "x ");
        window.ask_to_save();
        let mut said = Vec::new();
        window.until("not cut", |window| {
            said.push(window.message().to_owned());
            window.away().is_some() && window.local.saving.is_none()
        });
        window.local.poll_background();
        let is_last = matches!(at, Step::Swap | Step::Confirm);
        let waits = if is_last {
            "Save of notes.txt was cut off. ede checks it when web1 is back."
        } else {
            "Save of notes.txt waits for web1"
        };
        assert_eq!(window.message(), waits, "{at:?}");
        assert!(window.local.tab.screen.modified, "{at:?}");
        let is_result = |text: &String| text.starts_with("Saved") || text.contains("failed");
        assert!(!said.iter().any(is_result), "{at:?}: {said:?}");
        assert_eq!(window.results(), [], "{at:?}");
        // Whoever closes the tab now is asked.
        window.act(Action::Guard(After::Close(window.tab("notes.txt"))));
        let asks = window
            .inbox
            .try_iter()
            .any(|event| matches!(event, Event::Guard(_, _, true)));
        assert!(asks, "{at:?}");
        window.act(Action::CancelGuard);

        window.connections.pass(hold.next_try());
        window.saved();
        assert_eq!(window.message(), "Saved notes.txt to web1", "{at:?}");
        assert!(!window.local.tab.screen.modified, "{at:?}");
        assert_eq!(fs::read_to_string(&notes).unwrap(), expected, "{at:?}");
        assert_eq!(setup.remote.names(), ["notes.txt"], "{at:?}");
        let results = window.results();
        assert!(
            matches!(results[..], [(_, SaveResult::Saved)]),
            "{at:?}: {results:?}"
        );
        // The next drop begins with a short wait again.
        window.connections.pass(Duration::from_secs(60));
        window.local.poll_background();
    }
    window.close();
}

/// The files of the server as soon as it is connected again. The window has not looked
/// yet then, so no save has begun.
#[track_caller]
fn files_again(connections: &Connections, hold: &Hold) -> Files {
    let until = deadline();
    loop {
        if let Some(files) = hold.files() {
            return files;
        }
        if let Some(Away::Reconnecting {
            next: Some(next), ..
        }) = connections.away(&web1())
        {
            connections.pass(next);
        }
        assert!(Instant::now() < until);
        connections.poll();
        thread::sleep(Duration::from_millis(1));
    }
}

/// The disk of a server can hang for one file. Then every try to save that file
/// ends the connection. The other files are saved, and the tries have an end. A
/// network that is gone again and again is no such reason.
#[test]
fn a_save_without_an_answer_is_not_tried_for_ever() {
    let Some(setup) = Setup::new() else { return };
    let [big, small] = ["big.txt", "small.txt"].map(|name| setup.remote.write(name, b"one\n"));
    let mut window = setup.window();
    window.open(&[&small, &big]);
    let connections = window.connections.clone();
    let hold = connections.hold(&web1());
    // The save with this number, from 0, has no answer.
    let hangs = |at: usize, is_network: bool| {
        let files = files_again(&connections, &hold);
        let (hung, saves) = (files.clone(), AtomicUsize::new(0));
        files.at_each_step(move |step| {
            if step == Step::Faithful && saves.fetch_add(1, Ordering::Relaxed) == at {
                if is_network {
                    hung.cut();
                } else {
                    hung.give_up();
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
    hangs(0, true);
    window.insert("mine ");
    window.ask_to_save();
    window.act(Action::Switch(window.tab("small.txt")));
    window.insert("mine ");
    window.ask_to_save();
    for _ in 0..3 {
        cut(&mut window);
        hangs(0, true);
    }
    cut(&mut window);
    hangs(0, false);
    cut(&mut window);
    assert_eq!(window.results(), []);
    assert_eq!(fs::read_to_string(&small).unwrap(), "one\n");
    // Now the other one goes first.
    hangs(1, false);
    cut(&mut window);
    assert_eq!(fs::read_to_string(&small).unwrap(), "mine one\n");
    assert_eq!(fs::read_to_string(&big).unwrap(), "one\n");
    let [small_id, big_id] = ["small.txt", "big.txt"].map(|name| window.tab(name));
    assert_eq!(
        window.results(),
        [(small_id, SaveResult::Saved), (big_id, SaveResult::Failed)]
    );
    window.act(Action::Switch(big_id));
    window.settled();
    let failed = "big.txt — Save failed: web1 stopped answering twice. \
                  Your edits are still in this Tab.";
    assert_eq!(window.message(), failed);
    assert!(window.local.tab.screen.modified);
    window.come_back(&setup);
    assert!(window.local.saving.is_none() && window.local.saves.is_empty());
    window.save(None);
    assert_eq!(fs::read_to_string(&big).unwrap(), "mine one\n");

    // A Save As that waits behind such a save has its turn all the same.
    window.results();
    hangs(0, false);
    window.insert("new ");
    window.ask_to_save();
    let copy = setup.remote.path("copy.txt");
    window.act(Action::Save(Some(copy.clone())));
    assert_eq!(window.local.saves.len(), 1);
    cut(&mut window);
    hangs(0, false);
    cut(&mut window);
    window.come_back(&setup);
    window.saved();
    assert_eq!(
        window.results(),
        [(big_id, SaveResult::Failed), (big_id, SaveResult::Saved)]
    );
    assert_eq!(fs::read_to_string(&big).unwrap(), "mine one\n");
    assert_eq!(fs::read_to_string(&copy).unwrap(), "mine new one\n");
    window.close();
}

/// The connections of a window to web1, and where each of them ends.
struct Ends {
    connections: Connections,
    hold: Hold,
}

/// Why a connection ends at a step.
#[derive(Clone, Copy, Debug)]
enum End {
    Network,
    /// The server does not answer any more.
    Server,
}

impl Ends {
    fn of(window: &Window) -> Self {
        Self {
            connections: window.connections.clone(),
            hold: window.connections.hold(&web1()),
        }
    }

    /// The next connection ends at this step.
    #[track_caller]
    fn at(&self, at: Step, end: End) {
        let files = files_again(&self.connections, &self.hold);
        let ending = files.clone();
        files.at_each_step(move |step| {
            if step == at {
                match end {
                    End::Network => ending.cut(),
                    End::Server => {
                        ending.give_up();
                        while !ending.are_gone() {
                            thread::sleep(Duration::from_millis(1));
                        }
                    }
                }
            }
            Ok(())
        });
    }

    /// Nothing is wrong with the next connection.
    #[track_caller]
    fn nowhere(&self) {
        files_again(&self.connections, &self.hold).at_each_step(|_| Ok(()));
    }
}

impl Window {
    /// Wait until the connection has ended, and with it the save on it.
    #[track_caller]
    fn is_cut(&mut self) {
        self.until("not cut", |window| {
            window.away().is_some() && window.local.saving.is_none()
        });
    }
}

const GIVEN_UP: &str =
    "Save failed: web1 stopped answering twice. Your edits are still in this Tab.";

/// A save that was cut off at its last step is tried until ede knows what became of
/// it. When it is known that the text is not there, the tries have an end again.
#[test]
fn a_save_that_did_not_arrive_is_not_tried_for_ever() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let copy = setup.remote.path("copy.txt");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.insert("mine ");
    let id = window.tab("notes.txt");
    let ends = Ends::of(&window);
    for (to, waits_at) in [(None, Step::Faithful), (Some(&copy), Step::Room)] {
        let name = to.map_or("notes.txt", |_| "copy.txt");
        ends.at(Step::Swap, End::Network);
        window.act(Action::Save(to.cloned()));
        window.is_cut();
        assert!(window.local.tab.uncertain.is_some());
        // Nobody could look yet, and that has no end.
        for _ in 0..3 {
            ends.at(Step::Arrived, End::Network);
            window.is_cut();
            assert!(window.local.tab.uncertain.is_some());
        }
        // It is not there, and what holds it up now is the network.
        for _ in 0..3 {
            ends.at(waits_at, End::Network);
            window.is_cut();
            assert!(window.local.tab.uncertain.is_none());
            window.local.poll_background();
            assert_eq!(window.message(), format!("Save of {name} waits for web1"));
        }
        ends.at(waits_at, End::Server);
        window.is_cut();
        assert_eq!(window.results(), []);
        ends.at(waits_at, End::Server);
        window.is_cut();
        assert_eq!(window.results(), [(id, SaveResult::Failed)]);
        assert_eq!(window.message(), GIVEN_UP);
        window.come_back(&setup);
        assert!(window.local.saves.is_empty());
        assert!(window.local.tab.screen.modified);
        assert_eq!(fs::read_to_string(&notes).unwrap(), "one\n");
        assert!(!copy.exists());
        window.connections.pass(Duration::from_secs(60));
        window.local.poll_background();
    }
    window.save(None);
    assert_eq!(fs::read_to_string(&notes).unwrap(), "mine one\n");
    window.close();
}

/// The server does not answer to the last step of a save, each time. After the second
/// time ede only looks, as often as it takes, and does not send the text once more.
#[test]
fn a_save_without_an_answer_to_its_last_step_has_an_end() {
    for (is_new, has_arrived) in [(false, false), (false, true), (true, false), (true, true)] {
        let what = format!("Save As: {is_new}, arrived: {has_arrived}");
        let Some(setup) = Setup::new() else { return };
        let notes = setup.remote.write("notes.txt", b"one\n");
        let to = is_new.then(|| setup.remote.path("copy.txt"));
        let mut window = setup.window();
        window.open(&[&notes]);
        window.insert("mine ");
        let id = window.tab("notes.txt");
        let ends = Ends::of(&window);
        ends.at(Step::Swap, End::Server);
        window.act(Action::Save(to.clone()));
        window.is_cut();
        let last = [Step::Swap, Step::Confirm][usize::from(has_arrived)];
        for at in [last, Step::Arrived, Step::Arrived] {
            assert!(window.local.tab.uncertain.is_some(), "{what}");
            assert_eq!(window.results(), [], "{what}");
            ends.at(at, End::Server);
            window.is_cut();
        }
        // No new text is sent.
        ends.at(Step::Room, End::Network);
        window.saved();
        assert!(window.away().is_none(), "{what}");
        assert!(window.local.tab.uncertain.is_none(), "{what}");
        assert_eq!(window.local.tab.screen.modified, !has_arrived, "{what}");
        let path = to.as_ref().unwrap_or(&notes);
        if has_arrived {
            assert_eq!(window.results(), [(id, SaveResult::Saved)], "{what}");
            assert_eq!(window.local.tab.screen.path.as_ref(), Some(path));
            assert_eq!(fs::read_to_string(path).unwrap(), "mine one\n");
        } else {
            assert_eq!(window.results(), [(id, SaveResult::Failed)], "{what}");
            assert_eq!(window.message(), GIVEN_UP);
            assert_eq!(fs::read_to_string(&notes).unwrap(), "one\n");
            assert_eq!(setup.remote.names(), ["notes.txt"]);
        }
        window.close();
    }
}

/// What the user saves behind a Save As is meant for its new name. It does not go into
/// the file that the tab has still when ede gives the Save As up.
#[test]
fn a_save_behind_a_save_as_that_is_given_up_ends_with_it() {
    // Where the connection ends the first time, and whether the user saves before the
    // second try or during it.
    for (at, is_during) in [(Step::Swap, false), (Step::Room, false), (Step::Room, true)] {
        let what = format!("{at:?}, during: {is_during}");
        let Some(setup) = Setup::new() else { return };
        let notes = setup.remote.write("notes.txt", b"one\n");
        let copy = setup.remote.path("copy.txt");
        let mut window = setup.window();
        window.open(&[&notes]);
        window.insert("mine ");
        let id = window.tab("notes.txt");
        let ends = Ends::of(&window);
        ends.at(at, End::Server);
        window.act(Action::Save(Some(copy.clone())));
        window.is_cut();
        let save = |window: &mut Window| {
            window.insert("more ");
            window.ask_to_save();
            window.results();
        };
        if is_during {
            // The second try waits for the user.
            let files = files_again(&ends.connections, &ends.hold);
            let [is_there, may_go] = [(); 2].map(|()| Arc::new(AtomicUsize::new(0)));
            let (ending, there, goes) = (files.clone(), is_there.clone(), may_go.clone());
            files.at_each_step(move |step| {
                if step == Step::Room {
                    there.store(1, Ordering::Release);
                    while goes.load(Ordering::Acquire) == 0 {
                        thread::sleep(Duration::from_millis(1));
                    }
                    ending.give_up();
                    while !ending.are_gone() {
                        thread::sleep(Duration::from_millis(1));
                    }
                }
                Ok(())
            });
            window.until("no second try", |_| is_there.load(Ordering::Acquire) == 1);
            save(&mut window);
            may_go.store(1, Ordering::Release);
        } else {
            save(&mut window);
            ends.at(Step::Room, End::Server);
        }
        window.is_cut();
        assert_eq!(window.results(), [(id, SaveResult::Failed)], "{what}");
        assert_eq!(window.message(), GIVEN_UP, "{what}");
        assert_eq!(window.local.saves.len(), 0, "{what}");
        ends.nowhere();
        window.come_back(&setup);
        assert_eq!(fs::read_to_string(&notes).unwrap(), "one\n", "{what}");
        assert_eq!(setup.remote.names(), ["notes.txt"], "{what}");
        assert!(window.local.tab.screen.modified, "{what}");
        // From now on the user means the file again.
        window.save(None);
        assert_eq!(fs::read_to_string(&notes).unwrap(), "mine more one\n");
        window.close();
    }
}

/// The user chooses another name while the last try of a Save As is still to come.
#[test]
fn a_save_as_behind_one_that_is_given_up_has_its_turn() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let [copy, other] = ["copy.txt", "other.txt"].map(|name| setup.remote.path(name));
    let mut window = setup.window();
    window.open(&[&notes]);
    window.insert("1 ");
    let id = window.tab("notes.txt");
    let ends = Ends::of(&window);
    ends.at(Step::Swap, End::Server);
    window.act(Action::Save(Some(copy)));
    window.is_cut();
    for (text, to) in [("2 ", None), ("3 ", Some(&other)), ("4 ", None)] {
        window.insert(text);
        window.act(Action::Save(to.cloned()));
    }
    ends.at(Step::Room, End::Server);
    window.is_cut();
    assert_eq!(window.results(), [(id, SaveResult::Failed)]);
    ends.nowhere();
    window.saved();
    assert_eq!(window.results(), [(id, SaveResult::Saved)]);
    assert_eq!(fs::read_to_string(&notes).unwrap(), "one\n");
    assert_eq!(fs::read_to_string(&other).unwrap(), "1 2 3 4 one\n");
    assert_eq!(setup.remote.names(), ["notes.txt", "other.txt"]);
    assert!(!window.local.tab.screen.modified);
    window.close();
}

/// A save that is given up leaves the tab as it was, also when nobody knew for a while
/// what became of its text.
#[test]
fn a_tab_is_as_it_was_after_a_save_that_is_given_up() {
    for (at, is_new) in [
        (Step::Room, false),
        (Step::Swap, false),
        (Step::Room, true),
        (Step::Swap, true),
    ] {
        let what = format!("{at:?}, Save As: {is_new}");
        let Some(setup) = Setup::new() else { return };
        let notes = setup.remote.write("notes.txt", b"one\n");
        let to = is_new.then(|| setup.remote.path("copy.txt"));
        let mut window = setup.window();
        window.open(&[&notes]);
        // Save As of a tab without edits.
        if !is_new {
            window.insert("mine ");
        }
        let ends = Ends::of(&window);
        ends.at(at, End::Server);
        window.act(Action::Save(to));
        window.is_cut();
        ends.at(Step::Room, End::Server);
        window.is_cut();
        assert_eq!(window.message(), GIVEN_UP, "{what}");
        if !is_new {
            assert!(window.local.tab.screen.modified, "{what}");
            window.act(Action::Command(Command::Undo));
        }
        ends.nowhere();
        window.until("not back", |window| window.away().is_none());
        assert_eq!(window.text(), "one\n", "{what}");
        assert!(!window.local.tab.screen.modified, "{what}");
        window.close();
    }
}

/// C9 (stage 8): the file is neither the old one nor the new one after a save
/// that was cut off at its last step. A newer save waits behind that one.
#[test]
fn a_save_that_is_cut_off_can_be_a_conflict() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    let hold = window.connections.hold(&web1());
    window.connections.pass(Duration::ZERO);
    for (at, theirs) in [
        (Step::Swap, false),
        (Step::Confirm, false),
        (Step::Confirm, true),
    ] {
        window.results();
        let before = window.text();
        let files = hold.files().unwrap();
        let cut = files.clone();
        files.at_each_step(move |step| {
            if step == at {
                cut.cut();
            }
            Ok(())
        });
        window.insert("a ");
        window.ask_to_save();
        window.until("not cut", |window| {
            window.away().is_some() && window.local.saving.is_none()
        });
        setup.remote.server.go();
        window.insert("b ");
        window.ask_to_save();
        assert_eq!(window.local.saves.len(), 2);
        if theirs {
            fs::write(&notes, "theirs\n").unwrap();
        }
        window.come_back(&setup);
        window.saved();
        let results = window.results();
        assert_eq!(window.text(), format!("a b {before}"));
        if theirs {
            assert!(
                matches!(results[..], [(_, SaveResult::Conflict(_))]),
                "{results:?}"
            );
            assert_eq!(fs::read(&notes).unwrap(), b"theirs\n");
            assert!(window.local.tab.screen.modified);
            break;
        }
        let expected = [SaveResult::Saved, SaveResult::Saved];
        assert_eq!(
            results
                .iter()
                .map(|result| result.1.clone())
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(fs::read_to_string(&notes).unwrap(), window.text());
        assert!(!window.local.tab.screen.modified);
        window.connections.pass(Duration::from_secs(60));
        window.local.poll_background();
    }
    window.close();
}

/// C8 (stage 8): Save As waits as well, and another name can take its place.
#[test]
fn save_as_waits_for_the_server() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.lose(&setup);
    window.insert("new ");
    for name in ["wrong.txt", "right.txt"] {
        window.act(Action::Save(Some(setup.remote.path(name))));
        window.local.poll_background();
        assert_eq!(window.message(), format!("Save of {name} waits for web1"));
    }
    window.come_back(&setup);
    window.saved();
    assert_eq!(setup.remote.names(), ["notes.txt", "right.txt"]);
    assert_eq!(window.tabs(), ["right.txt"]);
    assert_eq!(
        fs::read(setup.remote.path("right.txt")).unwrap(),
        b"new one\n"
    );
    assert_eq!(fs::read(&notes).unwrap(), b"one\n");
    window.close();
}

/// C10 (stage 8): a tab without its text waits for the server, and one that is
/// closed meanwhile asks for nothing any more.
#[test]
fn opening_waits_for_the_server() {
    let Some(setup) = Setup::new() else { return };
    let names = ["one.txt", "two.txt", "three.txt"];
    let paths = names.map(|name| setup.remote.write(name, name.as_bytes()));
    let mut window = setup.window();
    window.launch(&[&paths[0], &paths[1], &paths[2]]);
    window.settled();
    let (two, three) = (window.tab("two.txt"), window.tab("three.txt"));
    // One is cut off while its text comes. Nobody tries before the clock goes on.
    window.connections.pass(Duration::ZERO);
    let files = window.connections.hold(&web1()).files().unwrap();
    let cut = files.clone();
    let was_reading = Arc::<AtomicBool>::default();
    let reads = was_reading.clone();
    files.at_each_step(move |step| {
        if step == Step::Read {
            reads.store(true, Ordering::Release);
            cut.cut();
        }
        Ok(())
    });
    let waits = |window: &mut Window| window.message() == "Waiting for web1…";
    window.act(Action::Switch(two));
    window.until("does not wait", waits);
    assert!(was_reading.load(Ordering::Acquire));
    setup.remote.server.go();
    window.act(Action::Switch(three));
    window.until("does not wait", waits);
    assert!(window.local.tab.screen.loading);
    window.act(Action::RemoveTab(three));
    window.act(Action::Switch(two));
    window.local.poll_background();
    assert_eq!(window.tabs(), ["one.txt", "two.txt"]);
    window.come_back(&setup);
    window.settled();
    assert_eq!(window.text(), "two.txt");
    window.until("still wanted", |window| {
        window.local.servers.downloads.is_empty()
    });
    assert_eq!(window.told().len(), 2);
    window.close();
}

/// C10 (stage 8): the files that were named at launch wait too.
#[test]
fn a_launch_goes_on_when_the_server_is_back() {
    let Some(setup) = Setup::new() else { return };
    let one = setup.remote.write("one.txt", b"one\n");
    let mut window = setup.window();
    // Somebody is logged in already, and the server answers slowly.
    let hold = window.connections.hold(&web1());
    let files = hold.logged_in();
    setup.remote.server.freeze();
    window.launch(&[&one]);
    window.until("not asked", |window| {
        window
            .local
            .servers
            .looks
            .iter()
            .any(|look| look.task.is_some())
    });
    files.cut();
    window.until("does not wait", |window| {
        window.away().is_some()
            && window
                .local
                .servers
                .looks
                .iter()
                .all(|look| look.task.is_none())
    });
    window.come_back(&setup);
    window.settled();
    assert_eq!(window.text(), "one\n");
    window.close();
}

/// C14 (stage 8): what others wrote meanwhile is there after the reconnect.
#[test]
fn a_change_during_a_drop_reaches_the_tab() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.lose(&setup);
    fs::write(&notes, "theirs\n").unwrap();
    window.come_back(&setup);
    let back = Instant::now();
    window.until("not refreshed", |window| window.text() == "theirs\n");
    // Not only with the next look, which comes every five seconds.
    assert!(back.elapsed() < Duration::from_secs(4));
    window.close();
}

/// C5 (stage 8): whoever types, saves or comes back to the session does not
/// wait for the next try.
#[test]
fn the_user_makes_ede_try_at_once() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    let here = window.session();
    window.open(&[&notes]);
    let there = window.session();
    type Does = fn(&mut Window, [Id; 2]);
    let all: [(&str, Does); 3] = [
        ("typing", |window, _| window.insert("x")),
        ("save", |window, _| window.ask_to_save()),
        ("session", |window, [here, there]| {
            window.act(Action::SelectSession(here));
            window.act(Action::SelectSession(there));
        }),
    ];
    for (what, does) in all {
        window.lose(&setup);
        let hold = window.connections.hold(&web1());
        for _ in 0..4 {
            window.connections.pass(hold.next_try());
        }
        assert!(hold.next_try() > Duration::from_secs(8));
        setup.remote.server.come_back();
        does(&mut window, [here, there]);
        window.until(what, |_| hold.files().is_some());
        window.saved();
        window.connections.pass(Duration::from_secs(60));
        window.local.poll_background();
    }
    // Looking around in a file is no sign of that.
    window.lose(&setup);
    let hold = window.connections.hold(&web1());
    window.connections.pass(Duration::from_secs(40));
    let next = hold.next_try();
    window.act(Action::Command(Command::SelectAll));
    assert_eq!(hold.next_try(), next);
    window.close();
}

/// C11 (stage 8): without the user's connection the text stays, and a save waits
/// for the user.
#[test]
fn disconnect_leaves_the_text() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.insert("a ");
    window.act(Action::Disconnect(web1()));
    window.until("still connected", |_| setup.connections() == 0);
    assert_eq!(window.told(), ["Disconnected from web1"]);
    assert_eq!(window.away(), Some(Away::Disconnected));
    assert_eq!(window.text(), "a one\n");
    window.insert("b ");
    window.ask_to_save();
    let waits = "Save of notes.txt waits for web1. Use Reconnect.";
    assert_eq!(window.message(), waits);
    window.connections.pass(Duration::from_secs(120));
    for _ in 0..20 {
        window.local.poll_background();
    }
    assert_eq!(setup.logins(), 1);
    window.reconnect();
    window.saved();
    assert_eq!(window.told(), ["Reconnected to web1"]);
    assert_eq!(fs::read(&notes).unwrap(), b"a b one\n");
    assert_eq!(setup.logins(), 2);
    window.close();
}

/// A tab whose save waits for a server that is away can be closed. The user is
/// asked, and what they discard is not written later.
#[test]
fn a_save_that_waits_does_not_keep_a_tab() {
    let Some(setup) = Setup::new() else { return };
    let one = setup.remote.write("one.txt", b"one\n");
    let two = setup.remote.write("two.txt", b"two\n");
    let mut window = setup.window();
    window.open(&[&one, &two]);
    let tab = window.tab("two.txt");
    window.lose(&setup);
    window.insert("new ");
    window.ask_to_save();
    window.results();
    window.act(Action::Guard(After::Close(tab)));
    let asked = window.inbox.try_iter().find_map(|event| match event {
        Event::Guard(_, after, asks) => Some((after, asks)),
        _ => None,
    });
    assert_eq!(asked, Some((After::Close(tab), true)));
    window.act(Action::Discard(After::Close(tab), None));
    window.until("still there", |window| {
        let events: Vec<_> = window.inbox.try_iter().collect();
        events
            .iter()
            .any(|event| matches!(event, Event::Proceed(..)))
    });
    // Nothing is left of it, also if the server is back before the tab has gone.
    assert!(window.local.saves.is_empty());
    window.act(Action::RemoveTab(tab));
    window.until("not closed", |window| window.tabs() == ["one.txt"]);
    window.come_back(&setup);
    window.settled();
    assert_eq!(fs::read(&two).unwrap(), b"two\n");
    window.close();
}

/// A search over all tabs does not wait for the text of one whose server is
/// away. It says that it did not look there.
#[test]
fn a_search_does_not_wait_for_a_server() {
    let Some(setup) = Setup::new() else { return };
    let one = setup.remote.write("one.txt", b"word\n");
    let two = setup.remote.write("two.txt", b"word\n");
    let mut window = setup.window();
    window.launch(&[&one, &two]);
    window.settled();
    window.lose(&setup);
    window.act(search("word", true));
    window.until("it did not end", |window| !window.local.search.busy());
    let outcomes = &window.local.search.status.outcomes;
    let told: Vec<_> = outcomes
        .iter()
        .map(|outcome| (outcome.count, &*outcome.message))
        .collect();
    assert_eq!(
        told,
        [(1, "Complete"), (0, "Skipped: Not connected to web1")]
    );
    window.come_back(&setup);
    window.act(search("word", true));
    window.until("it did not end", |window| !window.local.search.busy());
    window.close();
}

/// Look for this text, in the tab on screen or in all.
fn search(literal: &str, all: bool) -> Action {
    Action::Search(SearchRequest {
        replacement_scope: None,
        navigation: None,
        query: Query {
            literal: literal.into(),
            ..Query::default()
        },
        replacement: String::new(),
        all,
        operation: Operation::List,
        browse: all,
        expected: None,
        folder: None,
        count: None,
    })
}

/// Two saves of the same text are both done, whatever becomes of the first one:
/// the second can come while that runs, and when it was cut off. A new name goes
/// behind it as well.
#[test]
fn a_save_of_the_same_text_is_no_failure() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    let hold = window.connections.hold(&web1());
    let mut expected = "one\n".to_owned();
    for (is_cut, name) in [
        (false, None),
        (true, None),
        (false, Some(1)),
        (true, Some(2)),
    ] {
        let what = format!("{is_cut} {name:?}");
        let path = name.map(|name| setup.remote.path(format!("copy{name}.txt")));
        window.connections.pass(Duration::from_secs(60));
        window.local.poll_background();
        window.results();
        let files = hold.files().unwrap();
        let cut = files.clone();
        files.at_each_step(move |step| {
            if is_cut && step == Step::Confirm {
                cut.cut();
            }
            Ok(())
        });
        let before = window.local.tab.screen.path.clone().unwrap();
        window.insert("a ");
        expected.insert_str(0, "a ");
        window.act(Action::Save(None));
        if is_cut {
            window.until("not cut", |window| {
                window.away().is_some() && window.local.saving.is_none()
            });
            setup.remote.server.go();
        }
        window.act(Action::Save(path.clone()));
        if is_cut {
            window.come_back(&setup);
        }
        window.saved();
        let results: Vec<_> = window.results().into_iter().map(|it| it.1).collect();
        assert_eq!(results, [SaveResult::Saved, SaveResult::Saved], "{what}");
        for path in [Some(before), path].into_iter().flatten() {
            assert_eq!(fs::read_to_string(path).unwrap(), expected, "{what}");
        }
        assert!(!window.local.tab.screen.modified, "{what}");
    }
    assert_eq!(
        setup.remote.names(),
        ["copy1.txt", "copy2.txt", "notes.txt"]
    );
    window.close();
}

/// A new tab whose first save was cut off has its name. The next save asks for
/// none, and writes what is there then.
#[test]
fn a_new_tab_is_saved_again_after_a_cut() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.act(Action::New);
    window.settled();
    window.insert("first ");
    window.connections.pass(Duration::ZERO);
    let files = window.connections.hold(&web1()).files().unwrap();
    let cut = files.clone();
    files.at_each_step(move |step| {
        if step == Step::Confirm {
            cut.cut();
        }
        Ok(())
    });
    let path = setup.remote.path("new.txt");
    window.act(Action::Save(Some(path.clone())));
    window.until("not cut", |window| {
        window.away().is_some() && window.local.saving.is_none()
    });
    setup.remote.server.go();
    window.insert("second ");
    window.inbox.try_iter().for_each(drop);
    window.ask_to_save();
    let asked = |event| matches!(event, Event::NeedSaveAs(..));
    assert!(!window.inbox.try_iter().any(asked));
    window.come_back(&setup);
    window.saved();
    assert_eq!(fs::read_to_string(&path).unwrap(), window.text());
    assert_eq!(window.text(), "first second ");
    assert_eq!(window.tabs(), ["notes.txt", "new.txt"]);
    assert!(!window.local.tab.screen.modified);
    window.close();
}

/// What the user writes in a new tab is kept for a crash, also while its save
/// waits for a server, which can take for ever.
#[test]
fn a_new_tab_that_waits_is_stored() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.local.set_shared_interval(Duration::from_millis(1));
    for (name, at) in [("waits.txt", Step::Create), ("cut.txt", Step::Confirm)] {
        window.act(Action::New);
        window.settled();
        let tab = window.local.tab.screen.tab.unwrap();
        window.insert("first ");
        window.until("not stored", |window| !window.local.awaits_checkpoint(tab));
        window.connections.pass(Duration::ZERO);
        let files = window.connections.hold(&web1()).files().unwrap();
        let cut = files.clone();
        files.at_each_step(move |step| {
            if step == at {
                cut.cut();
            }
            Ok(())
        });
        let path = setup.remote.path(name);
        window.act(Action::Save(Some(path.clone())));
        window.until("not cut", |window| {
            window.away().is_some() && window.local.saving.is_none()
        });
        setup.remote.server.go();
        window.insert("second ");
        assert!(window.local.awaits_checkpoint(tab));
        // What it says of the save is not told again.
        let said = "Save of a file waits for web1";
        window.local.tab.screen.message = said.into();
        window.until("not stored", |window| !window.local.awaits_checkpoint(tab));
        assert_eq!(window.message(), said);
        // The save writes the text of its moment, and the tab goes on.
        window.come_back(&setup);
        window.saved();
        assert_eq!(fs::read_to_string(&path).unwrap(), "first ", "{name}");
        assert_eq!(window.text(), "first second ");
        assert!(window.local.tab.screen.modified);
        window.save(None);
        assert_eq!(fs::read_to_string(&path).unwrap(), "first second ");
        window.connections.pass(Duration::from_secs(60));
        window.local.poll_background();
    }
    window.close();
}

/// A save that waits for another one at its last steps gives that up with its
/// connection: what it left on the server is removed at the next login.
#[test]
fn a_save_that_waits_for_its_turn_leaves_no_file() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.connections.pass(Duration::ZERO);
    let lock = crate::recovery::open_server_save_lock(&setup.options().root).unwrap();
    let turn = crate::recovery::lock_file(&lock, &Cancellation::default()).unwrap();
    window.insert("new ");
    window.act(Action::Save(None));
    window.until("nothing written", |_| setup.remote.names().len() == 2);
    thread::sleep(Duration::from_millis(100));
    window.lose(&setup);
    window.until("still at it", |window| window.local.saving.is_none());
    assert_eq!(window.message(), "Save of notes.txt waits for web1");
    window.come_back(&setup);
    drop(turn);
    window.saved();
    assert_eq!(fs::read(&notes).unwrap(), b"new one\n");
    assert_eq!(setup.remote.names(), ["notes.txt"]);
    window.close();
}

/// A save that waits holds up no typing, however much that is, also when it
/// waited for another window first.
#[test]
fn a_save_that_waits_twice_holds_up_no_typing() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut options = OpenOptions::default();
    options.limits.undo_transactions = 1;
    options.limits.undo_bytes = 128 << 10;
    let mut window = setup.window_with(options);
    window.open(&[&notes]);
    let lock = crate::recovery::open_file_save_lock(&setup.options().root).unwrap();
    let turn = crate::recovery::lock_file(&lock, &Cancellation::default()).unwrap();
    window.insert("new ");
    window.ask_to_save();
    assert_eq!(window.message(), "Waiting for another save to finish");
    window.lose(&setup);
    drop(turn);
    window.until("does not wait", |window| {
        window.message() == "Save of notes.txt waits for web1"
    });
    // So much that the document has to tidy up several times.
    for text in ["a", "b"].repeat(40) {
        window.act(Action::Command(Command::SelectAll));
        window.insert(&text.repeat(64 << 10));
        window.local.poll_background();
    }
    assert_eq!(window.text(), "b".repeat(64 << 10));
    window.come_back(&setup);
    window.saved();
    assert_eq!(fs::read(&notes).unwrap(), b"new one\n");
    window.close();
}

/// To quit, the user gives up one save and then stays because of the next: the
/// first tab says that its save is gone.
#[test]
fn a_save_that_is_given_up_waits_no_more() {
    let Some(setup) = Setup::new() else { return };
    let names = ["one.txt", "two.txt"];
    let paths = names.map(|name| setup.remote.write(name, b"text\n"));
    let mut window = setup.window();
    window.open(&[&paths[0], &paths[1]]);
    window.lose(&setup);
    let tabs = names.map(|name| window.tab(name));
    for (tab, name) in tabs.into_iter().zip(names) {
        window.act(Action::Switch(tab));
        window.insert("new ");
        window.ask_to_save();
        assert_eq!(window.message(), format!("Save of {name} waits for web1"));
    }
    window.act(Action::Guard(After::QuitTab(tabs[0])));
    window.act(Action::Discard(After::QuitTab(tabs[0]), None));
    window.act(Action::Guard(After::QuitTab(tabs[1])));
    window.act(Action::CancelGuard);
    assert_eq!(window.message(), "Save of two.txt waits for web1");
    window.act(Action::Switch(tabs[0]));
    assert_eq!(window.message(), "Save of one.txt was given up");
    assert!(window.local.tab.screen.modified);
    window.come_back(&setup);
    window.saved();
    assert_eq!(fs::read(&paths[0]).unwrap(), b"text\n");
    assert_eq!(fs::read(&paths[1]).unwrap(), b"new text\n");
    window.close();
}

/// Do this, and cut the save that it begins at its last step, when the server
/// has the file.
#[track_caller]
fn cut_off(window: &mut Window, setup: &Setup, action: Action) {
    cut_off_at(window, setup, Step::Confirm, action);
}

#[track_caller]
fn cut_off_at(window: &mut Window, setup: &Setup, at: Step, action: Action) {
    window.connections.pass(Duration::ZERO);
    let files = window.connections.hold(&web1()).files().unwrap();
    let cut = files.clone();
    files.at_each_step(move |step| {
        if step == at {
            cut.cut();
        }
        Ok(())
    });
    window.act(action);
    window.until("not cut", |window| {
        window.away().is_some() && window.local.saving.is_none()
    });
    setup.remote.server.go();
}

/// Answer Quit with Discard for this file, which is when `discarded` is called, once more
/// if nobody knows what became of its save, and then stay.
#[track_caller]
fn give_up(window: &mut Window, name: &str, discarded: impl Fn()) {
    give_up_in(window, After::QuitTab(window.tab(name)), discarded);
}

/// The same in another question about a tab.
#[track_caller]
fn give_up_in(window: &mut Window, after: After, discarded: impl Fn()) {
    window.act(Action::Guard(after));
    let mut acknowledged = None;
    for _ in 0..2 {
        window.inbox.try_iter().for_each(drop);
        window.act(Action::Discard(after, acknowledged));
        discarded();
        let mut goes_on = false;
        window.until("no answer", |window| {
            window.inbox.try_iter().any(|event| match event {
                Event::Uncertain(_, _, job) => {
                    acknowledged = Some(job);
                    true
                }
                Event::Proceed(..) => {
                    goes_on = true;
                    true
                }
                _ => false,
            })
        });
        if goes_on {
            break;
        }
    }
    window.act(Action::CancelGuard);
}

/// Close, answered with Save, leaves the tab open while the server is away. Then
/// that save is one like any other, also when one before it changes what the tab
/// is.
#[test]
fn a_save_of_a_close_goes_on_without_it() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    for is_new in [true, false] {
        let mut window = setup.window();
        window.open(&[&notes]);
        if is_new {
            window.act(Action::New);
            window.settled();
        }
        window.insert("first ");
        let path = setup
            .remote
            .path(if is_new { "new.txt" } else { "named.txt" });
        cut_off(&mut window, &setup, Action::Save(Some(path.clone())));
        window.insert("second ");
        let close = After::Close(window.local.tab.screen.tab.unwrap());
        window.act(Action::Guard(close));
        window.act(Action::SaveGuard(close, None));
        window.local.poll_background();
        assert!(window.local.waiting_guard.is_none());
        window.come_back(&setup);
        window.saved();
        assert_eq!(fs::read_to_string(&path).unwrap(), window.text());
        assert!(window.text().starts_with("first second "));
        assert!(!window.local.tab.screen.modified);
        window.close();
    }
}

/// A Save and a Save As of one tab can both wait. Another Save gives both the
/// newer text, and each writes it.
#[test]
fn a_save_and_a_save_as_wait_side_by_side() {
    let Some(setup) = Setup::new() else { return };
    for as_first in [true, false] {
        let notes = setup.remote.write("notes.txt", b"one\n");
        let copy = setup.remote.path(if as_first { "a.txt" } else { "b.txt" });
        let mut window = setup.window();
        window.open(&[&notes]);
        window.connections.pass(Duration::ZERO);
        let files = window.connections.hold(&web1()).files().unwrap();
        let cut = files.clone();
        let (go, wait) = mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        files.at_each_step(move |step| {
            if step == Step::Create {
                let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(20));
                cut.cut();
            }
            Ok(())
        });
        window.insert("a ");
        let saves = [Some(copy.clone()), None];
        let order = if as_first { [0, 1] } else { [1, 0] };
        for at in order {
            window.act(Action::Save(saves[at].clone()));
        }
        assert_eq!(window.local.saves.len(), 1, "one runs");
        go.send(()).unwrap();
        window.until("not cut", |window| {
            window.away().is_some() && window.local.saving.is_none()
        });
        setup.remote.server.go();
        assert_eq!(window.local.saves.len(), 2);
        window.insert("b ");
        window.ask_to_save();
        window.results();
        window.come_back(&setup);
        window.saved();
        let results = window.results();
        assert_eq!(results.len(), 2, "{results:?}");
        for (_, result) in results {
            assert_eq!(result, SaveResult::Saved);
        }
        assert_eq!(fs::read_to_string(&copy).unwrap(), "a b one\n");
        assert!(!window.local.tab.screen.modified);
        window.close();
    }
}

/// Save As to the name of a Save As that was cut off is another save of the same
/// file. One that is refused leaves the save that waits.
#[test]
fn a_save_as_does_not_get_in_its_own_way() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.act(Action::New);
    window.settled();
    window.insert("first ");
    let path = setup.remote.path("new.txt");
    cut_off(&mut window, &setup, Action::Save(Some(path.clone())));
    window.told();
    // The user wants another name, and then the first one after all.
    let never = setup.remote.path("never.txt");
    for (text, path) in [("sec", &never), ("ond ", &path)] {
        window.insert(text);
        window.act(Action::Save(Some(path.clone())));
        assert_eq!(window.told(), [""; 0]);
        assert_eq!(window.local.saves.len(), 2);
    }
    window.act(Action::Switch(window.tab("notes.txt")));
    window.insert("x ");
    window.ask_to_save();
    let busy = "Save As destination is busy in another tab or save";
    window.act(Action::Save(Some(path.clone())));
    assert!(window.told().iter().any(|told| told.contains(busy)));
    assert_eq!(window.local.saves.len(), 3);
    // The same name twice while both wait.
    let other = setup.remote.path("other.txt");
    for text in ["y ", "z "] {
        window.insert(text);
        window.act(Action::Save(Some(other.clone())));
        assert_eq!(window.told(), [""; 0]);
        assert_eq!(window.local.saves.len(), 3);
    }
    window.come_back(&setup);
    window.saved();
    assert_eq!(fs::read_to_string(&path).unwrap(), "first second ");
    assert_eq!(fs::read_to_string(&other).unwrap(), "x y z one\n");
    assert_eq!(fs::read(&notes).unwrap(), b"one\n");
    assert!(!never.exists());
    window.close();
}

/// After a conflict the user saves a copy, which is no new name for the tab, also
/// when it was cut off.
#[test]
fn a_copy_that_was_cut_off_is_not_the_file_of_the_tab() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let mut window = setup.window();
    window.open(&[&notes]);
    window.insert("mine ");
    fs::write(&notes, "theirs\n").unwrap();
    window.results();
    window.act(Action::Save(None));
    window.saved();
    let results = window.results();
    let [(_, SaveResult::Conflict(conflict))] = results[..] else {
        panic!("{results:?}");
    };
    let copy = setup.remote.path("copy.txt");
    let action = Action::SaveConflictCopy(conflict, copy.clone());
    cut_off(&mut window, &setup, action);
    window.told();
    window.act(Action::Save(Some(copy.clone())));
    let told = window.told();
    assert!(told.iter().any(|told| told.contains("busy")), "{told:?}");
    assert_eq!(window.local.saves.len(), 1);
    window.come_back(&setup);
    window.saved();
    assert_eq!(fs::read(&copy).unwrap(), b"mine one\n");
    assert_eq!(fs::read(&notes).unwrap(), b"theirs\n");
    window.close();
}
