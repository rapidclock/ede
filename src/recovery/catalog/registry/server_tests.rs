//! Sessions on a server: what is stored, and that their paths are not taken
//! for paths of this computer.

use super::{
    closing::tests::{create, named, options, scratch},
    *,
};
use crate::{
    editor::shared::{DeleteTarget, identify},
    recovery::{
        catalog::{TabKind, codec},
        profile::{create_session, transact, transact_tab},
    },
    ssh::address::Kind,
};
use std::{fs, sync::Arc};

const FILE: &str = "/srv/notes.txt";

fn server(text: &str) -> Server {
    let (user, name) = match text.split_once('@') {
        Some((user, name)) => (Some(user.into()), name),
        None => (None, text),
    };
    let (name, port) = match name.split_once(':') {
        Some((name, port)) => (name, Some(port.parse().unwrap())),
        None => (name, None),
    };
    Server {
        name: name.into(),
        user,
        port,
        kind: Kind::Other,
    }
}

/// A new session on a server, or on this computer for an empty text.
fn session(registry: &mut Registry, on: &str) -> Session {
    let on = (!on.is_empty()).then(|| server(on));
    let id = create_session(registry, String::new(), None, on).unwrap();
    read(registry, id)
}

fn read(registry: &Registry, id: Id) -> Session {
    registry.snapshot(Some(id), None).unwrap().unwrap().session
}

fn rename(registry: &mut Registry, id: Id, name: &str) -> io::Result<()> {
    let change = Change::Rename {
        id,
        expected_name: read(registry, id).name,
        name: name.into(),
    };
    transact(registry, change).map(drop)
}

#[test]
fn a_session_shows_its_server_after_its_name() {
    let folder = tempfile::tempdir().unwrap();
    let mut registry = Registry::open(options(folder.path())).unwrap();
    for (on, label) in [
        ("web1", "Session 1 @ web1"),
        ("rt@web1", "Session 2 @ rt@web1"),
        ("web1:2222", "Session 3 @ web1:2222"),
        ("rt@web1:2222", "Session 4 @ rt@web1:2222"),
        ("", "Session 5"),
    ] {
        let session = session(&mut registry, on);
        assert_eq!(session.label(), label);
        assert_eq!(session.name, None);
    }
    let session = session(&mut registry, "web1");
    rename(&mut registry, session.id, "Logs").unwrap();
    let session = read(&registry, session.id);
    assert_eq!(session.name.as_deref(), Some("Logs"));
    assert_eq!(session.label(), "Logs @ web1");
    let error = rename(&mut registry, session.id, "Logs @ web2").unwrap_err();
    assert_eq!(
        error.to_string(),
        "A Session's name cannot contain \" @ \". ede adds the server's name itself."
    );
    rename(&mut registry, session.id, "").unwrap();
    assert_eq!(read(&registry, session.id).label(), "Session 6 @ web1");
    // Names are compared without the server.
    let local = create(&mut registry, "Logs").id;
    let error = rename(&mut registry, session.id, "logs").unwrap_err();
    assert_eq!(error.to_string(), "That session name is in use");
    rename(&mut registry, local, "a @ b").unwrap();
}

/// C17: ede 0.4 refuses a profile with a server's session, and takes back one
/// that has none any more.
#[test]
fn ede_0_4_refuses_a_server_session() {
    let folder = tempfile::tempdir().unwrap();
    let options = options(folder.path());
    let mut registry = Registry::open(options.clone()).unwrap();
    let there = session(&mut registry, "web1");
    named(&mut registry, there.id, Path::new(FILE));
    drop(registry);
    let bytes = fs::read(options.root.join("catalog")).unwrap();
    let error = ede_0_4::upgrade_locked(&options).unwrap_err();
    assert_eq!(error.to_string(), "Unknown session record kind");
    assert_eq!(fs::read(options.root.join("catalog")).unwrap(), bytes);

    let mut registry = Registry::open(options.clone()).unwrap();
    let kept = read(&registry, there.id);
    assert_eq!(kept, there.clone_with(&kept));
    let survey = registry.close_survey(there.id).unwrap();
    let close = Change::Close(CloseBatch {
        session: (there.id, survey.session.membership),
        viewers: Vec::new(),
        tabs: vec![Approved::of(&survey.tabs[0])],
        destination: None,
        checkpoints: Vec::new(),
    });
    transact(&mut registry, close).unwrap();
    drop(registry);
    ede_0_4::upgrade_locked(&options).unwrap();
}

impl Session {
    /// This with what a tab that was added changes.
    fn clone_with(&self, tab: &Self) -> Self {
        Self {
            membership: tab.membership,
            focus: tab.focus,
            ..self.clone()
        }
    }
}

/// C17: a path of a server is the whole path from its top.
#[test]
fn a_relative_path_is_refused() {
    let folder = tempfile::tempdir().unwrap();
    let mut registry = Registry::open(options(folder.path())).unwrap();
    let there = session(&mut registry, "web1").id;
    let change = TabChange::Add {
        session: there,
        id: Id::fresh().unwrap(),
        kind: NewTab::Named("srv/notes.txt".into()),
    };
    assert!(transact_tab(&mut registry, change).is_err());
}

fn moving(registry: &Registry, tabs: &[Tab], to: Id) -> Change {
    let at = |id| (id, read(registry, id).membership);
    let item = |tab: &Tab| MoveItem {
        at: tab.into(),
        base: match tab.kind {
            TabKind::Scratch { content, .. } => Some(content),
            _ => None,
        },
        checkpoint: None,
    };
    Change::Move(MoveBatch {
        source: at(tabs[0].session),
        destination: at(to),
        items: tabs.iter().map(item).collect(),
        group: None,
    })
}

/// C13: a tab of a file stays with the files of its computer.
#[test]
fn a_file_moves_only_within_its_computer() {
    let folder = tempfile::tempdir().unwrap();
    let mut registry = Registry::open(options(folder.path())).unwrap();
    let there = |on: &str| format!("notes.txt is on {on} and can only move to a Session on {on}");
    let here =
        |on: &str| format!("notes.txt is on this computer and cannot move to a Session on {on}");
    for (from, to, refused) in [
        ("web1", "web1", None),
        ("rt@web1:22", "rt@web1:22", None),
        ("", "", None),
        ("web1", "", Some(there("web1"))),
        ("web1", "web2", Some(there("web1"))),
        ("web1", "rt@web1", Some(there("web1"))),
        ("rt@web1", "web1", Some(there("rt@web1"))),
        ("web1:22", "web1", Some(there("web1:22"))),
        ("", "web1", Some(here("web1"))),
        ("", "rt@web1:22", Some(here("rt@web1:22"))),
    ] {
        let source = session(&mut registry, from).id;
        let target = session(&mut registry, to).id;
        let text = scratch(&mut registry, source, "text");
        let file = named(&mut registry, source, Path::new(FILE));
        let change = moving(&registry, &[text.clone(), file.clone()], target);
        let result = transact(&mut registry, change).map(drop);
        assert_eq!(result.err().map(|error| error.to_string()), refused);
        if refused.is_some() {
            // A tab without a file moves anywhere.
            let change = moving(&registry, &[text], target);
            transact(&mut registry, change).unwrap();
        }
    }
}

/// C13: the same for a group, of which every tab has to fit.
#[test]
fn a_group_with_a_file_stays_with_its_computer() {
    let folder = tempfile::tempdir().unwrap();
    let mut registry = Registry::open(options(folder.path())).unwrap();
    let source = session(&mut registry, "web1").id;
    let same = session(&mut registry, "web1").id;
    let local = session(&mut registry, "").id;
    let text = scratch(&mut registry, source, "text");
    let file = named(&mut registry, source, Path::new(FILE));
    let place = Change::Place(PlaceBatch {
        session: source,
        tabs: [&text, &file]
            .map(|tab| PlaceTab {
                at: tab.into(),
                from: Placement::Ungrouped,
                name: String::new(),
            })
            .into(),
        to: PlaceTo::NewGroup {
            name: "Docs".into(),
            color: 0,
        },
    });
    let request = Id::fresh().unwrap();
    crate::recovery::profile::transact_request(&mut registry, request, place).unwrap();
    let group = registry.published_group(request).unwrap();
    for (to, refused) in [
        (
            local,
            Some("notes.txt is on web1 and can only move to a Session on web1"),
        ),
        (same, None),
    ] {
        let Change::Move(batch) = moving(&registry, &[text.clone(), file.clone()], to) else {
            unreachable!()
        };
        let change = Change::Move(MoveBatch {
            group: Some(group),
            ..batch
        });
        let result = transact(&mut registry, change).map(drop);
        let error = result.err().map(|error| error.to_string());
        assert_eq!(error.as_deref(), refused);
    }
}

/// A file of this computer is renamed or deleted: a server's file with the
/// same path is another one.
#[test]
fn a_change_here_leaves_the_same_path_there_alone() {
    let folder = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(folder.path()).unwrap();
    let options = options(&base);
    let mut registry = Registry::open(options.clone()).unwrap();
    let mut peer = Registry::open(options).unwrap();
    let dir = base.join("dir");
    fs::create_dir(&dir).unwrap();
    let file = dir.join("notes.txt");
    fs::write(&file, "text").unwrap();
    let here = session(&mut registry, "").id;
    let there = session(&mut registry, "web1").id;
    let local = named(&mut registry, here, &file);
    let remote = named(&mut registry, there, &file);

    // The other window edits and saves the server's file meanwhile.
    peer.claim((&remote).into(), None, Work::Dirty).unwrap();
    peer.claim_save_in_place((&remote).into(), file.clone())
        .unwrap();
    let target = DeleteTarget::new(&dir, identify(&dir).unwrap());
    let survey = registry.delete_survey(&target).unwrap();
    assert_eq!(survey, Default::default());
    peer.release_save_in_place((&remote).into()).unwrap();
    let request = Id::fresh().unwrap();
    peer.reserve_save_as((&remote).into(), None, request, dir.join("other.txt"))
        .unwrap();
    assert_eq!(registry.delete_survey(&target).unwrap(), Default::default());

    // Nor does it keep a file here from that name, but one there.
    named(&mut registry, here, &dir.join("other.txt"));
    let there_too = session(&mut registry, "web1").id;
    let elsewhere = session(&mut registry, "web2").id;
    named(&mut registry, elsewhere, &dir.join("other.txt"));
    let change = TabChange::Add {
        session: there_too,
        id: Id::fresh().unwrap(),
        kind: NewTab::Named(dir.join("other.txt")),
    };
    let error = transact_tab(&mut registry, change).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Another window reserved this Save As path"
    );

    let to = base.join("moved");
    let renamed = Renamed::new(&dir);
    let spellings = registry.check_retarget(&renamed, &to).unwrap();
    assert_eq!(spellings, [(dir.clone(), to.clone())]);
    retarget(&mut registry, spellings, None);
    assert_eq!(path(&registry, &local), to.join("notes.txt"));
    assert_eq!(path(&registry, &remote), file);
}

fn retarget(registry: &mut Registry, spellings: Vec<(PathBuf, PathBuf)>, on: Option<Server>) {
    let change = Change::RetargetPaths {
        spellings,
        server: on,
    };
    transact(registry, change).unwrap();
}

/// The path that a tab has now.
fn path(registry: &Registry, tab: &Tab) -> PathBuf {
    let view = registry.snapshot(Some(tab.session), None).unwrap().unwrap();
    let row = view.tabs.into_iter().find(|row| row.id == tab.id).unwrap();
    match row.kind {
        TabKind::Named { path, .. } => path,
        _ => unreachable!(),
    }
}

/// A new folder session on a server, or on this computer for an empty text.
fn folder_session(registry: &mut Registry, on: &str, root: &str) -> Session {
    let on = (!on.is_empty()).then(|| server(on));
    let id = create_session(registry, String::new(), Some(root.into()), on).unwrap();
    read(registry, id)
}

/// C1: a folder session on a server is named after its folder, and the names
/// of all sessions are told apart, wherever their folders are.
#[test]
fn a_folder_session_on_a_server_is_named_after_its_folder() {
    let folder = tempfile::tempdir().unwrap();
    let mut registry = Registry::open(options(folder.path())).unwrap();
    let root = "/home/rt/site";
    let first = folder_session(&mut registry, "web1", root);
    assert_eq!(first.label(), "site @ web1");
    assert_eq!(first.folder.as_ref().unwrap().root, Path::new(root));
    let second = folder_session(&mut registry, "web1", root);
    assert_eq!(second.label(), "site (2) @ web1");
    let elsewhere = folder_session(&mut registry, "rt@web2", root);
    assert_eq!(elsewhere.label(), "site (3) @ rt@web2");
    assert_eq!(folder_session(&mut registry, "", root).label(), "site (4)");
    assert_eq!(
        folder_session(&mut registry, "web1", "/").label(),
        "/ @ web1"
    );

    rename(&mut registry, second.id, "Logs").unwrap();
    assert_eq!(read(&registry, second.id).label(), "Logs @ web1");
    rename(&mut registry, second.id, "").unwrap();
    let restored = read(&registry, second.id);
    assert_eq!(restored, second);
}

/// C13: ede 0.4 refuses a profile with a folder session of a server.
#[test]
fn ede_0_4_refuses_a_folder_session_on_a_server() {
    let folder = tempfile::tempdir().unwrap();
    let options = options(folder.path());
    let mut registry = Registry::open(options.clone()).unwrap();
    let there = folder_session(&mut registry, "web1", "/srv/site");
    let panel = FolderPanel {
        width: 33,
        show_hidden: false,
        expanded: vec!["logs".into(), "logs/old".into()],
        ..FolderPanel::default()
    };
    let change = Change::FolderPanel {
        id: there.id,
        panel: panel.clone(),
    };
    transact(&mut registry, change).unwrap();
    drop(registry);
    let bytes = fs::read(options.root.join("catalog")).unwrap();
    let error = ede_0_4::upgrade_locked(&options).unwrap_err();
    assert_eq!(error.to_string(), "Unknown session record kind");
    assert_eq!(fs::read(options.root.join("catalog")).unwrap(), bytes);

    let registry = Registry::open(options).unwrap();
    let kept = read(&registry, there.id);
    assert_eq!(kept.server, there.server);
    assert_eq!(
        kept.folder.unwrap(),
        Folder {
            root: "/srv/site".into(),
            panel
        }
    );
}

/// C6: what follows an entry of a server that is renamed: the tabs and the
/// folder sessions of every session on that server, also those that reach it
/// through a link, and nothing with the same path elsewhere.
#[test]
fn a_rename_on_a_server_is_followed_on_that_server_only() {
    let folder = tempfile::tempdir().unwrap();
    let mut registry = Registry::open(options(folder.path())).unwrap();
    let sites = ["web1", "web1", "web2", "rt@web1", ""]
        .map(|on| folder_session(&mut registry, on, "/srv/site"));
    let tabs = sites
        .each_ref()
        .map(|session| named(&mut registry, session.id, Path::new("/srv/site/a.txt")));
    let linked = session(&mut registry, "web1").id;
    let linked = named(&mut registry, linked, Path::new("/home/rt/www/a.txt"));

    let there = server("web1");
    let mut asked = registry.paths_on(&there).unwrap();
    asked.sort();
    assert_eq!(
        asked,
        [
            "/home/rt/www/a.txt",
            "/srv/site",
            "/srv/site",
            "/srv/site/a.txt",
            "/srv/site/a.txt"
        ]
        .map(PathBuf::from)
    );
    let real = [
        ("/srv/site", "/srv/site"),
        ("/srv/site/a.txt", "/srv/site/a.txt"),
        ("/home/rt/www", "/srv/site"),
        ("/home/rt/www/a.txt", "/srv/site/a.txt"),
        ("/home/rt", "/home/rt"),
    ];
    let real = real.map(|(path, real)| (path.into(), real.into())).into();
    let paths = Resolved::There(there.clone(), Arc::new(real));
    let renamed = Renamed::on_server(Path::new("/srv/site"), false, paths);
    let spellings = registry
        .check_retarget(&renamed, Path::new("/srv/new"))
        .unwrap();
    assert_eq!(
        spellings,
        [("/srv/site", "/srv/new"), ("/home/rt/www", "/srv/new")]
            .map(|(from, to)| (from.into(), to.into()))
    );
    retarget(&mut registry, spellings, Some(there));
    for (index, (session, tab)) in sites.iter().zip(&tabs).enumerate() {
        let root = if index < 2 { "/srv/new" } else { "/srv/site" };
        let row = read(&registry, session.id);
        assert_eq!(row.folder.unwrap().root, Path::new(root));
        assert_eq!(path(&registry, tab), Path::new(root).join("a.txt"));
    }
    assert_eq!(path(&registry, &linked), Path::new("/srv/new/a.txt"));

    // Nor does a rename here move what is on a server.
    let spellings = vec![("/srv/site".into(), "/srv/old".into())];
    retarget(&mut registry, spellings, None);
    for (session, root) in sites.iter().zip(["new", "new", "site", "site", "old"]) {
        let row = read(&registry, session.id);
        assert_eq!(row.folder.unwrap().root, Path::new("/srv").join(root));
    }
}

/// C6: another window's save of a file of the server makes a rename there
/// wait. One of a file with the same path here, or on another server, does
/// not.
#[test]
fn a_save_on_the_server_holds_up_a_rename_there() {
    let folder = tempfile::tempdir().unwrap();
    let options = options(folder.path());
    let mut registry = Registry::open(options.clone()).unwrap();
    let dir = Path::new("/srv/dir");
    let to = Path::new("/srv/moved");
    let there = server("web1");
    let check = |registry: &Registry| {
        let paths = Resolved::There(there.clone(), Arc::default());
        let renamed = Renamed::on_server(dir, false, paths);
        registry.check_retarget(&renamed, to).map(drop)
    };
    for (on, waits) in [("web1", true), ("web2", false), ("", false)] {
        let mut peer = Registry::open(options.clone()).unwrap();
        let session = session(&mut registry, on).id;
        let row = named(&mut registry, session, &dir.join("a.txt"));
        peer.claim((&row).into(), None, Work::Dirty).unwrap();
        check(&registry).unwrap();
        peer.claim_save_in_place((&row).into(), dir.join("a.txt"))
            .unwrap();
        let error = check(&registry).err().map(|error| error.kind());
        assert_eq!(error, waits.then_some(io::ErrorKind::WouldBlock));
        peer.release_save_in_place((&row).into()).unwrap();

        let outside = named(&mut registry, session, Path::new("/srv/b.txt"));
        let request = Id::fresh().unwrap();
        peer.reserve_save_as((&outside).into(), None, request, dir.join("new.txt"))
            .unwrap();
        let error = check(&registry).err().map(|error| error.kind());
        assert_eq!(error, waits.then_some(io::ErrorKind::WouldBlock));
    }
}

/// What is written for a session here is what older versions know.
#[test]
fn a_local_session_is_written_as_before() {
    let folder = tempfile::tempdir().unwrap();
    let mut registry = Registry::open(options(folder.path())).unwrap();
    let session = session(&mut registry, "");
    let mut bytes = Vec::new();
    codec::write_record(&mut bytes, Record::Session(session)).unwrap();
    assert_eq!(bytes[4], 1);
}
