use super::*;
use crate::{
    document::{Document, Edit, OpenOptions, TextRange},
    recovery::Store,
};

fn options(directory: &Path) -> Options {
    Options {
        root: directory.join("state"),
        reserve_bytes: 0,
        ..Options::default()
    }
}

fn checkpoint(store: &mut Store, text: &str, order: u64, active: bool) -> Entry {
    let mut document = Document::new(OpenOptions::default()).unwrap();
    let cancel = Cancellation::default();
    document
        .apply(
            document.revision(),
            [Edit {
                range: TextRange::new(0, 0).unwrap(),
                text,
            }],
            &cancel,
        )
        .unwrap();
    store
        .checkpoint(
            Id::fresh().unwrap(),
            Some(document.snapshot().unwrap()),
            View {
                caret: order,
                order,
                active,
                ..View::default()
            },
            &cancel,
        )
        .unwrap()
}

#[test]
fn migrates_once_without_rewriting_legacy_objects() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let mut first = Store::open(options.clone()).unwrap();
    let unicode = checkpoint(&mut first, "ñ界\r\n", 0, true);
    let unicode_path = first.object_path(&unicode);
    let mut newest = Store::open(options.clone()).unwrap();
    let empty = checkpoint(&mut newest, "", 0, true);
    let empty_path = newest.object_path(&empty);
    drop(first);
    drop(newest);
    upgrade(&options).unwrap();
    let path = options.root.join("catalog");
    let bytes = fs::read(&path).unwrap();
    assert_eq!(&bytes[..8], MAGIC);
    assert_eq!(fs::read(&unicode_path).unwrap(), "ñ界\r\n".as_bytes());
    assert_eq!(fs::read(&empty_path).unwrap(), b"");
    upgrade(&options).unwrap();
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(Store::open(options).is_err());
    assert_eq!(fs::read(&path).unwrap(), bytes);
}

#[test]
fn refuses_upgrade_with_a_live_legacy_owner_without_rows() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let owner = Store::open(options.clone()).unwrap();
    let path = options.root.join("catalog");
    let bytes = fs::read(&path).unwrap();
    let error = upgrade(&options).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(fs::read(&path).unwrap(), bytes);
    drop(owner);
    upgrade(&options).unwrap();
    assert_eq!(&fs::read(&path).unwrap()[..8], MAGIC);
}

#[test]
fn upgrade_cannot_pass_an_owner_between_registration_and_catalog_read() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let registered = Store::register(options.clone()).unwrap();
    let path = options.root.join("catalog");
    assert!(!path.exists());
    let error = upgrade(&options).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    assert!(!path.exists());
    drop(registered);
    upgrade(&options).unwrap();
    assert_eq!(&fs::read(&path).unwrap()[..8], MAGIC);
}

use super::registry::{Change, ChangeStatus, Registry};
use crate::document::FaultInjector;
use std::sync::{
    Arc, Barrier,
    atomic::{AtomicBool, Ordering},
};

#[derive(Debug)]
struct InterruptPublication {
    before_rename: bool,
    renamed: AtomicBool,
}

impl FaultInjector for InterruptPublication {
    fn check(&self, point: IoPoint) -> io::Result<()> {
        if point == IoPoint::Publish {
            if self.before_rename {
                return Err(io::Error::other("stopped before catalog rename"));
            }
            self.renamed.store(true, Ordering::Release);
        }
        if point == IoPoint::JournalSync && self.renamed.load(Ordering::Acquire) {
            return Err(io::Error::other("the block is not confirmed"));
        }
        if point == IoPoint::DirectorySync && self.renamed.swap(false, Ordering::AcqRel) {
            return Err(io::Error::other("stopped after catalog rename"));
        }
        Ok(())
    }
}

fn committed(status: ChangeStatus) -> u64 {
    match status {
        ChangeStatus::Committed(generation) => generation,
        ChangeStatus::Uncertain { request, error } => panic!("request {request:?}: {error}"),
    }
}

/// The complete old catalog survives a failed rename; a retry after rename keeps one copy.
#[test]
fn interrupted_upgrade_restores_exactly_once() {
    let fixture = tempfile::tempdir().unwrap();
    let mut options = options(fixture.path());
    let mut old = Store::open(options.clone()).unwrap();
    let entry = checkpoint(&mut old, "durable 界", 0, true);
    let object = old.object_path(&entry);
    drop(old);
    let path = options.root.join("catalog");
    let original = fs::read(&path).unwrap();

    for before_rename in [true, false] {
        options.faults = Some(Arc::new(InterruptPublication {
            before_rename,
            renamed: AtomicBool::new(false),
        }));
        assert!(upgrade(&options).is_err());
        let bytes = fs::read(&path).unwrap();
        if before_rename {
            assert_eq!(bytes, original);
        } else {
            assert_eq!(&bytes[..8], MAGIC);
        }
        assert_eq!(fs::read(&object).unwrap(), "durable 界".as_bytes());
    }

    options.faults = None;
    upgrade(&options).unwrap();
    let rows: Vec<_> = Reader::open(&path)
        .unwrap()
        .collect::<io::Result<_>>()
        .unwrap();
    assert!(
        matches!(&rows[..], [Record::Session(Session { focus: Some(focus), .. }), Record::Tab(tab)] if *focus == entry.id && tab.id == entry.id)
    );
}

/// Imported pages preserve view metadata and failed-object references. All
/// entries become ordinary tabs, however many there are.
#[test]
fn migration_keeps_every_tab_and_missing_objects_in_the_owning_session() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let mut old = Store::open(options.clone()).unwrap();
    let count = 160;
    let document = Document::new(OpenOptions::default()).unwrap();
    let cancel = Cancellation::default();
    let mut ids = Vec::new();
    for order in 0..count as u64 {
        let id = Id::fresh().unwrap();
        let entry = old
            .checkpoint(
                id,
                Some(document.snapshot().unwrap()),
                View {
                    order,
                    top: order,
                    active: order == 1,
                    ..View::default()
                },
                &cancel,
            )
            .unwrap();
        if order == 0 {
            fs::remove_file(old.object_path(&entry)).unwrap();
        }
        ids.push(id);
    }
    let retired = ids.pop().unwrap();
    old.discard(retired, &cancel).unwrap();
    drop(old);
    upgrade(&options).unwrap();
    let mut rows = Reader::open(&options.root.join("catalog")).unwrap();
    let Record::Session(default) = rows.next().unwrap().unwrap() else {
        panic!("missing default session");
    };
    assert_eq!(default.focus, Some(ids[1]));
    for (order, id) in ids.into_iter().enumerate() {
        let Record::Tab(tab) = rows.next().unwrap().unwrap() else {
            panic!("missing imported tab at {order}");
        };
        assert_eq!(tab.id, id);
        assert_eq!(tab.session, default.id);
        assert_eq!(tab.order, order as u64);
        assert_eq!(tab.view.unwrap().view.top, order as u64);
        let TabKind::Scratch {
            recovery,
            diagnostic,
            ..
        } = tab.kind
        else {
            panic!("legacy tab was converted");
        };
        assert_eq!(recovery, order == 0);
        assert_eq!(diagnostic.is_empty(), order != 0);
    }
    assert!(rows.next().is_none());
}

#[test]
fn catalog_round_trips_native_path_and_view_binding() {
    use std::os::unix::ffi::OsStringExt;
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    upgrade(&options).unwrap();
    let path = options.root.join("catalog");
    let mut rows = Reader::open(&path).unwrap();
    let Record::Session(default) = rows.next().unwrap().unwrap() else {
        panic!("missing default session");
    };
    let named = Record::Tab(Tab {
        id: Id::fresh().unwrap(),
        session: default.id,
        order: 0,
        membership: 2,
        placement: Placement::Ungrouped,
        kind: TabKind::Named {
            path: std::ffi::OsString::from_vec(b"/tmp/file-\xff".to_vec()).into(),
            diagnostic: String::new(),
        },
        view: Some(SavedView {
            binding: Binding::Named(NamedVersion {
                device: 1,
                inode: 19,
                len: 2048,
                modified: (-10, 999_999_999),
                changed: (100, 3),
            }),
            view: View {
                caret: 1024,
                anchor: 2050,
                top: 8,
                left: 5,
                preferred: Some(u64::MAX),
                ..View::default()
            },
        }),
    });
    publish(
        &options,
        2,
        [Ok(Record::Session(default)), Ok(named.clone())],
    )
    .unwrap()
    .confirmed()
    .unwrap();
    assert_eq!(Reader::open(&path).unwrap().nth(1).unwrap().unwrap(), named);
}

/// The audit accepts a session with any number of tabs, and of scratches that
/// Recovery retains.
#[test]
fn audit_accepts_a_session_with_thousands_of_tabs() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    upgrade(&options).unwrap();
    let path = options.root.join("catalog");
    let Record::Session(default) = Reader::open(&path).unwrap().next().unwrap().unwrap() else {
        panic!("missing default session");
    };
    let publish_tabs = |generation, ordinary: usize| {
        let tabs = (0..ordinary + 2).map(|order| {
            Record::Tab(Tab {
                id: Id(0x100 + order as u128),
                session: default.id,
                order: order as u64,
                membership: 1,
                placement: Placement::Ungrouped,
                kind: if order < ordinary {
                    TabKind::Named {
                        path: format!("/tmp/file-{order}").into(),
                        diagnostic: String::new(),
                    }
                } else {
                    TabKind::Scratch {
                        content: 1,
                        creator: Id(0x71),
                        object: Id(0x72),
                        len: 4,
                        format: Format::default(),
                        recovery: true,
                        diagnostic: String::new(),
                    }
                },
                view: None,
            })
        });
        let records = std::iter::once(Record::Session(default.clone())).chain(tabs);
        publish(&options, generation, records.map(Ok))
    };
    for (generation, tabs) in [(2, 150), (3, 2_000)] {
        publish_tabs(generation, tabs).unwrap().confirmed().unwrap();
        assert_eq!(audit::validate(&path).unwrap(), generation);
    }
}

#[test]
fn invalid_catalog_references_and_unknown_data_are_never_published() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    upgrade(&options).unwrap();
    let path = options.root.join("catalog");
    let original = fs::read(&path).unwrap();
    let Record::Session(mut default) = Reader::open(&path).unwrap().next().unwrap().unwrap() else {
        panic!("missing default session");
    };
    default.focus = Some(Id::fresh().unwrap());
    assert!(publish(&options, 2, [Ok(Record::Session(default))]).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
    let mut corrupt = original;
    corrupt[28] = 0x7f;
    fs::write(&path, &corrupt).unwrap();
    assert!(upgrade(&options).is_err());
    assert_eq!(fs::read(&path).unwrap(), corrupt);
}

#[test]
fn overlapping_allocations_use_distinct_ids_and_current_maximum() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let start = Barrier::new(2);
    std::thread::scope(|scope| {
        let children: Vec<_> = (0..2)
            .map(|_| {
                scope.spawn(|| {
                    let mut registry = Registry::open(options.clone()).unwrap();
                    start.wait();
                    registry
                        .change(
                            Id::fresh().unwrap(),
                            Change::Create {
                                name: String::new(),
                                folder: None,
                                server: None,
                            },
                        )
                        .unwrap()
                })
            })
            .collect();
        let mut results: Vec<_> = children
            .into_iter()
            .map(|job| committed(job.join().unwrap()))
            .collect();
        results.sort_unstable();
        assert_eq!(results, [2, 3]);
    });
    let registry = Registry::open(options).unwrap();
    let rows = registry.page(None).unwrap();
    assert_eq!(
        rows.iter().map(Session::label).collect::<Vec<_>>(),
        ["default", "Session 1", "Session 2"]
    );
    assert_ne!(rows[1].id, rows[2].id);
    assert_eq!(registry.page(Some(rows[1].cursor())).unwrap(), rows[2..]);
}

#[test]
fn names_are_trimmed_reserved_and_unique_and_renames_keep_ordinals() {
    let fixture = tempfile::tempdir().unwrap();
    let mut registry = Registry::open(options(fixture.path())).unwrap();
    let make = |name: &str| Change::Create {
        name: name.into(),
        folder: None,
        server: None,
    };
    registry
        .change(Id::fresh().unwrap(), make("  Straße  "))
        .unwrap();
    for name in ["STRASSE", "deFAULT", "sEsSiOn 03", "a\u{7}b"] {
        assert!(
            registry.change(Id::fresh().unwrap(), make(name)).is_err(),
            "{name:?}"
        );
    }
    let rows = registry.page(None).unwrap();
    let [default, first] = &rows[..] else {
        panic!("unexpected session count");
    };
    assert_eq!(first.label(), "Straße");
    let rename = |row: &Session, name: &str| Change::Rename {
        id: row.id,
        expected_name: row.name.clone(),
        name: name.into(),
    };
    assert!(
        registry
            .change(Id::fresh().unwrap(), rename(default, "try"))
            .is_err()
    );
    registry
        .change(Id::fresh().unwrap(), rename(first, ""))
        .unwrap();
    assert!(
        registry
            .change(Id::fresh().unwrap(), rename(first, "stale"))
            .is_err()
    );
    registry.change(Id::fresh().unwrap(), make("")).unwrap();
    let renamed = registry.page(None).unwrap();
    assert_eq!(renamed[1].id, first.id);
    assert_eq!(renamed[1].label(), "Session 1");
    assert_eq!(renamed[2].label(), "Session 2");
}

#[test]
fn uncertain_receipt_survives_a_peer_commit_and_completes_once() {
    #[derive(Debug, Default)]
    struct PauseSync(AtomicBool);

    impl FaultInjector for PauseSync {
        fn check(&self, point: IoPoint) -> io::Result<()> {
            if point == IoPoint::Publish {
                self.0.store(true, Ordering::Release);
            }
            if point.confirms_catalog() && self.0.load(Ordering::Acquire) {
                return Err(io::Error::other("directory sync blocked"));
            }
            Ok(())
        }
    }

    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let mut peer = Registry::open(options.clone()).unwrap();
    let pause = Arc::new(PauseSync::default());
    let mut owner = Registry::open(Options {
        faults: Some(pause.clone()),
        ..options
    })
    .unwrap();
    let request = Id::fresh().unwrap();
    let make = || Change::Create {
        name: String::new(),
        folder: None,
        server: None,
    };
    for _ in 0..2 {
        let result = owner.change(request, make()).unwrap();
        assert!(
            matches!(result, ChangeStatus::Uncertain { request: id, error }
            if id == request && error.to_string() == "directory sync blocked")
        );
    }
    assert!(owner.change(Id::fresh().unwrap(), make()).is_err());
    let peer_generation = committed(peer.change(Id::fresh().unwrap(), make()).unwrap());
    assert_eq!(peer_generation, 3);
    pause.0.store(false, Ordering::Release);
    assert_eq!(committed(owner.change(request, make()).unwrap()), 2);
    assert_eq!(
        peer.page(None)
            .unwrap()
            .iter()
            .map(Session::label)
            .collect::<Vec<_>>(),
        ["default", "Session 1", "Session 2"]
    );
}

/// Point EDE_LEGACY_EXECUTABLE at an unmodified build of 0.1.8 before running.
#[test]
#[ignore = "requires an unmodified Ede 0.1.8 executable"]
fn legacy_executable_refuses_upgraded_profile() {
    use nix::pty::{Winsize, openpty};
    use std::{
        ffi::OsStr,
        process::{Child, Command, Stdio},
        time::{Duration, Instant},
    };

    struct Running(Child);
    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn launch(executable: &OsStr, profile: &Path) -> (Running, File) {
        let size = Winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let terminal = openpty(&size, None).unwrap();
        let slave = File::from(terminal.slave);
        let child = Command::new(executable)
            .arg("--safe-config")
            .env("TERM", "xterm-256color")
            .env("EDE_STATE_DIR", profile)
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave))
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        (Running(child), File::from(terminal.master))
    }

    let executable = std::env::var_os("EDE_LEGACY_EXECUTABLE").expect("set EDE_LEGACY_EXECUTABLE");
    assert_eq!(
        Command::new(&executable)
            .arg("--version")
            .output()
            .unwrap()
            .stdout,
        b"ede 0.1.8\n"
    );
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let (mut running, _terminal) = launch(&executable, &options.root);
    let expiry = crate::test_support::deadline();
    while !options.root.join("catalog").exists() {
        assert!(
            running.0.try_wait().unwrap().is_none() && Instant::now() < expiry,
            "legacy editor failed to start"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        upgrade(&options).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    drop(running);

    upgrade(&options).unwrap();
    let path = options.root.join("catalog");
    let bytes = fs::read(&path).unwrap();
    let (mut rejected, _terminal) = launch(&executable, &options.root);
    let expiry = crate::test_support::deadline();
    let status = loop {
        if let Some(status) = rejected.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < expiry, "legacy editor did not reject V2");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(!status.success());
    let mut error = String::new();
    rejected
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut error)
        .unwrap();
    assert!(
        error.contains("Unsupported or corrupt recovery catalog"),
        "{error}"
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);
    upgrade(&options).unwrap();
}

#[test]
fn migration_skips_missing_newest_focus_for_an_older_eligible_focus() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let mut older = Store::open(options.clone()).unwrap();
    let mut newer = Store::open(options.clone()).unwrap();
    let oldest = checkpoint(&mut older, "first", 0, false);
    let eligible = checkpoint(&mut older, "keep focus", 1, true);
    let missing = checkpoint(&mut newer, "missing", 0, true);
    fs::remove_file(newer.object_path(&missing)).unwrap();
    drop(older);
    drop(newer);
    upgrade(&options).unwrap();
    let rows: Vec<_> = Reader::open(&options.root.join("catalog"))
        .unwrap()
        .collect::<io::Result<_>>()
        .unwrap();
    assert!(
        matches!(
            &rows[..],
            [Record::Session(Session { focus: Some(focus), .. }), Record::Tab(a), Record::Tab(b), Record::Tab(c)]
                if *focus == eligible.id && a.id == missing.id && b.id == oldest.id && c.id == eligible.id
        ),
        "{rows:?}"
    );
}

#[test]
fn ordinal_overflow_preserves_the_catalog() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let mut registry = Registry::open(options.clone()).unwrap();
    let default = registry.page(None).unwrap().remove(0);
    let last = Session {
        id: Id::fresh().unwrap(),
        ordinal: u64::MAX,
        created: 2,
        name: Some("Last".into()),
        membership: 2,
        focus: None,
        folder: None,
        server: None,
    };
    publish(
        &options,
        2,
        [Ok(Record::Session(default)), Ok(Record::Session(last))],
    )
    .unwrap()
    .confirmed()
    .unwrap();
    registry.page(None).unwrap();
    let path = options.root.join("catalog");
    let before = fs::read(&path).unwrap();
    let result = registry.change(
        Id::fresh().unwrap(),
        Change::Create {
            name: String::new(),
            folder: None,
            server: None,
        },
    );
    assert!(result.unwrap_err().to_string().contains("ordinal overflow"));
    assert_eq!(fs::read(&path).unwrap(), before);
}

/// M3. Hold real peer authority after selection, then publish different bytes before retry.
#[test]
fn move_batch_rechecks_peer_and_checkpoint_before_publication() {
    use super::registry::{MoveBatch, MoveItem, NewTab, TabAuthority, TabChange, Work};
    use crate::recovery::profile::{transact, transact_tab};
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let mut owner = Registry::open(options.clone()).unwrap();
    let mut peer = Registry::open(options.clone()).unwrap();
    let source = owner.page(None).unwrap()[0].id;
    let generation = transact(
        &mut owner,
        Change::Create {
            name: String::new(),
            folder: None,
            server: None,
        },
    )
    .unwrap();
    let destination = owner.created_at(generation).unwrap();
    let named = transact_tab(
        &mut owner,
        TabChange::Add {
            session: source,
            id: Id::fresh().unwrap(),
            kind: NewTab::Named(fixture.path().join("file")),
        },
    )
    .unwrap();
    let object = owner
        .writer()
        .prepare(None, &Cancellation::default())
        .unwrap();
    let scratch = transact_tab(
        &mut owner,
        TabChange::Add {
            session: source,
            id: Id::fresh().unwrap(),
            kind: NewTab::Scratch(object, View::default()),
        },
    )
    .unwrap();
    let at = TabAuthority::from(&scratch);
    let batch = |base| {
        Change::Move(MoveBatch {
            source: (source, scratch.membership),
            destination: (destination, generation),
            items: vec![
                MoveItem {
                    at: TabAuthority::from(&named),
                    base: None,
                    checkpoint: None,
                },
                MoveItem {
                    at,
                    base: Some(base),
                    checkpoint: None,
                },
            ],
            group: None,
        })
    };
    let before = || fs::read(options.root.join("catalog")).unwrap();
    let original = before();
    let request = Id::fresh().unwrap();
    let barrier = Arc::new(Barrier::new(2));
    std::thread::scope(|scope| {
        let gate = barrier.clone();
        let owner = &mut owner;
        let pending = scope.spawn(move || {
            let selected = batch(scratch.membership);
            gate.wait();
            gate.wait();
            owner.change(request, selected)
        });
        peer.claim(at, Some(scratch.membership), Work::Dirty)
            .unwrap();
        barrier.wait();
        barrier.wait();
        assert!(
            pending.join().unwrap().is_err(),
            "peer work must reject the entire move"
        );
    });
    assert_eq!(before(), original);
    let reservation = Id::fresh().unwrap();
    peer.reserve_save_as(
        at,
        Some(scratch.membership),
        reservation,
        fixture.path().join("copy"),
    )
    .unwrap();
    peer.release(at, Work::Dirty).unwrap();
    assert!(
        owner.change(request, batch(scratch.membership)).is_err(),
        "Save As reservation must block a move"
    );
    peer.release(at, Work::Transition(reservation)).unwrap();
    let checkpoint = peer
        .writer()
        .prepare(None, &Cancellation::default())
        .unwrap();
    let latest = transact(
        &mut peer,
        Change::Tab(TabChange::Checkpoint {
            at,
            base: scratch.membership,
            object: Some(checkpoint),
            view: View::default(),
        }),
    )
    .unwrap();
    let published = before();
    assert!(
        owner.change(request, batch(scratch.membership)).is_err(),
        "stale checkpoint must reject the batch"
    );
    assert_eq!(before(), published);
    for before_rename in [true, false] {
        let mut interrupted = Registry::open(Options {
            faults: Some(Arc::new(InterruptPublication {
                before_rename,
                renamed: AtomicBool::new(false),
            })),
            ..options.clone()
        })
        .unwrap();
        let result = interrupted.change(request, batch(latest));
        if before_rename {
            assert!(result.is_err());
            assert_eq!(before(), published);
        } else {
            assert!(matches!(result.unwrap(), ChangeStatus::Uncertain { .. }));
            let committed = interrupted.resolve(request).unwrap();
            assert_eq!(committed, latest + 1);
            assert!(
                matches!(interrupted.change(request,batch(latest)).unwrap(), ChangeStatus::Committed(value) if value==committed)
            );
        }
    }
    assert!(
        peer.snapshot(Some(source), None)
            .unwrap()
            .unwrap()
            .tabs
            .is_empty()
    );
    let view = peer.snapshot(Some(destination), None).unwrap().unwrap();
    assert_eq!(
        view.tabs.iter().map(|row| row.id).collect::<Vec<_>>(),
        [named.id, scratch.id]
    );
    assert_eq!(view.session.focus, Some(named.id));
    assert!(matches!(view.tabs[1].kind,TabKind::Scratch{content,..} if content==latest));
    assert!(peer.claim(at, Some(latest), Work::Dirty).is_err());
}

fn create_folder(registry: &mut Registry, root: &Path) -> Session {
    let generation = committed(
        registry
            .change(
                Id::fresh().unwrap(),
                Change::Create {
                    name: String::new(),
                    folder: Some(root.into()),
                    server: None,
                },
            )
            .unwrap(),
    );
    let id = registry.created_at(generation).unwrap();
    registry
        .page(None)
        .unwrap()
        .into_iter()
        .find(|session| session.id == id)
        .unwrap()
}

/// Folder sessions take the folder's name, with ` (N)` for repeats, ignoring
/// case and skipping reserved names, and keep their folder across a reopen.
#[test]
fn folder_sessions_take_unique_folder_names_and_persist() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let mut registry = Registry::open(options.clone()).unwrap();
    let src = fixture.path().join("src");
    let upper = fixture.path().join("other").join("SRC");
    let reserved = fixture.path().join("default");
    let first = create_folder(&mut registry, &src);
    let second = create_folder(&mut registry, &src);
    let third = create_folder(&mut registry, &upper);
    let default = create_folder(&mut registry, &reserved);
    let root = create_folder(&mut registry, Path::new("/"));
    assert_eq!(first.label(), "src");
    assert_eq!(second.label(), "src (2)");
    assert_eq!(third.label(), "SRC (3)");
    assert_eq!(default.label(), "default (2)");
    assert_eq!(root.label(), "/");
    assert_eq!(second.folder.as_ref().unwrap().root, src);
    assert_eq!(third.ordinal, first.ordinal + 2);
    assert!(
        registry
            .change(
                Id::fresh().unwrap(),
                Change::Create {
                    name: String::new(),
                    folder: Some("relative".into()),
                    server: None,
                },
            )
            .is_err()
    );
    drop(registry);
    let reopened = Registry::open(options).unwrap().page(None).unwrap();
    let labels: Vec<_> = reopened.iter().map(Session::label).collect();
    assert_eq!(
        labels,
        ["default", "src", "src (2)", "SRC (3)", "default (2)", "/"]
    );
    assert_eq!(reopened[2], second);
}

/// A custom name replaces the folder name and a blank rename restores it,
/// recomputed against the names in use at that time.
#[test]
fn folder_session_renames_keep_the_folder_and_blank_restores_its_name() {
    let fixture = tempfile::tempdir().unwrap();
    let mut registry = Registry::open(options(fixture.path())).unwrap();
    let src = fixture.path().join("src");
    let first = create_folder(&mut registry, &src);
    let rename = |row: &Session, name: &str| Change::Rename {
        id: row.id,
        expected_name: row.name.clone(),
        name: name.into(),
    };
    registry
        .change(Id::fresh().unwrap(), rename(&first, "Work"))
        .unwrap();
    let second = create_folder(&mut registry, &src);
    assert_eq!(second.label(), "src");
    let renamed = registry.page(None).unwrap().remove(1);
    assert_eq!(renamed.label(), "Work");
    assert_eq!(renamed.folder, first.folder);
    registry
        .change(Id::fresh().unwrap(), rename(&renamed, "  "))
        .unwrap();
    let restored = registry.page(None).unwrap().remove(1);
    assert_eq!(restored.label(), "src (2)");
    assert_eq!(restored.folder, first.folder);
}

/// Concurrent opens of one folder from separate instances get distinct names.
#[test]
fn concurrent_folder_opens_get_distinct_names() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let src = fixture.path().join("src");
    let start = Barrier::new(2);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                let mut registry = Registry::open(options.clone()).unwrap();
                start.wait();
                create_folder(&mut registry, &src);
            });
        }
    });
    let mut labels: Vec<_> = Registry::open(options)
        .unwrap()
        .page(None)
        .unwrap()
        .iter()
        .map(Session::label)
        .collect();
    labels.sort();
    assert_eq!(labels, ["default", "src", "src (2)"]);
}

/// F11: an in-place save advertised by a peer blocks a rename at or above
/// its file until it ends, even after the peer's dirty claim is released,
/// and takes no exclusive authority: another window can still claim the tab
/// dirty and the owner can still claim it for its own save.
#[test]
fn in_place_save_claim_blocks_retarget_until_released() {
    use super::registry::{NewTab, Renamed, TabAuthority, TabChange, Work};
    use crate::recovery::profile::transact_tab;
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let mut owner = Registry::open(options.clone()).unwrap();
    let mut peer = Registry::open(options).unwrap();
    let session = owner.page(None).unwrap()[0].id;
    let docs = fixture.path().join("docs");
    let file = docs.join("a.txt");
    let row = transact_tab(
        &mut owner,
        TabChange::Add {
            session,
            id: Id::fresh().unwrap(),
            kind: NewTab::Named(file.clone()),
        },
    )
    .unwrap();
    let at = TabAuthority::from(&row);
    let renamed = Renamed::new(&docs);
    let to = fixture.path().join("notes");

    peer.claim(at, None, Work::Dirty).unwrap();
    peer.claim_save_in_place(at, file.clone()).unwrap();
    peer.release(at, Work::Dirty).unwrap();
    let error = owner.check_retarget(&renamed, &to).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    // Not exclusive: the owner may still edit and save the tab.
    owner.claim(at, None, Work::Dirty).unwrap();
    owner.claim_save_in_place(at, file).unwrap();
    owner.release_save_in_place(at).unwrap();
    owner.release(at, Work::Dirty).unwrap();

    // Opening the file in another session is not a Save As: it goes ahead.
    let generation = crate::recovery::profile::transact(
        &mut owner,
        Change::Create {
            name: String::new(),
            folder: None,
            server: None,
        },
    )
    .unwrap();
    let other = owner.created_at(generation).unwrap();
    transact_tab(
        &mut owner,
        TabChange::Add {
            session: other,
            id: Id::fresh().unwrap(),
            kind: NewTab::Named(fixture.path().join("docs/a.txt")),
        },
    )
    .unwrap();

    peer.release_save_in_place(at).unwrap();
    owner.check_retarget(&renamed, &to).unwrap();

    // A save under a name the catalog no longer has is refused.
    let error = peer
        .claim_save_in_place(at, fixture.path().join("old/a.txt"))
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
}

/// D4: a catalog stage left by a crash during a publication is removed the
/// next time the profile is opened, under the registry lock (every
/// publication runs under it, so no live publish can own one).
#[test]
fn crashed_catalog_stages_are_removed_on_open() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    drop(Registry::open(options.clone()).unwrap());
    let catalog = fs::read(options.root.join("catalog")).unwrap();
    let stage = options.root.join("sessions-catalog-stage-crashed");
    fs::write(&stage, &catalog).unwrap();
    // A file that only looks similar is not ours to remove.
    let other = options.root.join("sessions-catalog-stagex");
    fs::write(&other, b"kept").unwrap();
    drop(Registry::open(options.clone()).unwrap());
    assert!(!stage.exists(), "a crashed catalog stage survived opening");
    assert!(other.exists());
    assert_eq!(fs::read(options.root.join("catalog")).unwrap(), catalog);
}

/// D4: an entry the sweep cannot remove does not stop it. The other
/// crashed catalog stages and an exited window's object stages are still
/// removed, and the blocker is left as it is.
#[test]
fn a_stage_that_cannot_be_removed_does_not_stop_the_sweep() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    drop(Registry::open(options.clone()).unwrap());
    // A directory cannot be removed as a file, even by root.
    let blockers = [
        options.root.join("sessions-catalog-stage-blocked"),
        options
            .root
            .join("objects")
            .join(format!("session-object-stage-{:032x}-blocked", 0xdeadu128)),
    ];
    for blocker in &blockers {
        fs::create_dir(blocker).unwrap();
        fs::write(blocker.join("inside"), b"kept").unwrap();
    }
    let stages: Vec<_> = (0..8)
        .map(|index| {
            options
                .root
                .join(format!("sessions-catalog-stage-crashed{index}"))
        })
        .chain((0..8).map(|index| {
            options.root.join("objects").join(format!(
                "session-object-stage-{:032x}-abc{index}",
                0xdeadu128
            ))
        }))
        .collect();
    for stage in &stages {
        fs::write(stage, b"abandoned").unwrap();
    }
    drop(Registry::open(options.clone()).unwrap());
    for stage in &stages {
        assert!(!stage.exists(), "{} survived the sweep", stage.display());
    }
    for blocker in &blockers {
        assert_eq!(fs::read(blocker.join("inside")).unwrap(), b"kept");
    }
}

/// A window whose liveness cannot be checked is treated as possibly live:
/// the sweep keeps its object stage. Here its instance entry is a file
/// instead of a directory, so the check fails rather than answers.
#[test]
fn a_stage_whose_owner_cannot_be_checked_is_kept() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    drop(Registry::open(options.clone()).unwrap());
    let owner = 0xbeefu128;
    let entry = options.root.join("instances").join(format!("{owner:032x}"));
    fs::write(&entry, b"not a directory").unwrap();
    let stage = options
        .root
        .join("objects")
        .join(format!("session-object-stage-{owner:032x}-abc"));
    fs::write(&stage, b"in progress").unwrap();
    drop(Registry::open(options.clone()).unwrap());
    assert_eq!(fs::read(&stage).unwrap(), b"in progress");
    assert_eq!(fs::read(&entry).unwrap(), b"not a directory");
}

/// An instance whose lease cannot be opened is treated as possibly live:
/// the sweep keeps its directory, state and lease, so its objects are never
/// reclaimed as an exited window's. The lease is readable by others, which
/// the private-file check refuses even for root.
#[test]
fn an_instance_whose_lease_cannot_be_checked_is_kept() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    drop(Registry::open(options.clone()).unwrap());
    let directory = options
        .root
        .join("instances")
        .join(format!("{:032x}", 0xbeefu128));
    fs::create_dir(&directory).unwrap();
    let state = directory.join("state");
    let lease = directory.join("lease");
    fs::write(&state, b"state").unwrap();
    fs::write(&lease, b"").unwrap();
    fs::set_permissions(&lease, fs::Permissions::from_mode(0o644)).unwrap();
    drop(Registry::open(options.clone()).unwrap());
    assert_eq!(fs::read(&state).unwrap(), b"state");
    assert!(lease.is_file(), "the unchecked lease was removed");
}

/// F2: a catalog this version cannot read (a newer format, or one cut
/// short or with extra bytes) is refused with a clear reason, and neither
/// the catalog nor any object is changed or removed.
#[test]
fn future_or_torn_catalog_is_refused_and_retained() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    drop(Registry::open(options.clone()).unwrap());
    let objects = options.root.join("objects");
    let object = objects.join(format!("{:032x}-{:032x}", 7u128, 9u128));
    fs::write(&object, b"an object the refused catalog may own").unwrap();
    let path = options.root.join("catalog");
    let bytes = fs::read(&path).unwrap();
    let listing = || {
        let mut names: Vec<_> = fs::read_dir(&objects)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let before = listing();
    let refused = |contents: &[u8]| {
        fs::write(&path, contents).unwrap();
        let error = Registry::open(options.clone())
            .err()
            .expect("opened a bad catalog");
        assert_eq!(
            fs::read(&path).unwrap(),
            contents,
            "the catalog was rewritten"
        );
        assert_eq!(listing(), before, "objects changed");
        error.to_string()
    };
    let mut future = bytes.clone();
    future[..8].copy_from_slice(b"EDECAT04");
    assert_eq!(
        refused(&future),
        "Unsupported recovery catalog; existing data retained"
    );
    for cut in [0, 7, 8, 23, bytes.len() - 1] {
        assert_eq!(
            refused(&bytes[..cut]),
            "Recovery catalog is damaged or truncated; existing data retained",
            "cut at {cut}"
        );
    }
    let mut trailing = bytes.clone();
    trailing.extend_from_slice(b"junk");
    assert_eq!(refused(&trailing), "Trailing session catalog bytes");
    fs::write(&path, &bytes).unwrap();
    drop(Registry::open(options.clone()).unwrap());
}

/// A catalog holding every kind of record and tab, for corruption sweeps.
fn every_kind(options: &Options) -> Vec<u8> {
    upgrade(options).unwrap();
    let path = options.root.join("catalog");
    let Record::Session(default) = Reader::open(&path).unwrap().next().unwrap().unwrap() else {
        panic!("missing default session");
    };
    let folder = Session {
        server: None,
        id: Id(0x51),
        ordinal: 1,
        created: 2,
        name: Some("project".into()),
        membership: 2,
        focus: None,
        folder: Some(Folder {
            root: "/tmp/project".into(),
            panel: FolderPanel {
                width: 30,
                expanded: vec!["src".into()],
                ..FolderPanel::default()
            },
        }),
    };
    let tab = |id: u128, order: u64, kind: TabKind, view: Option<SavedView>| {
        Record::Tab(Tab {
            id: Id(id),
            session: default.id,
            order,
            membership: 2,
            placement: match id {
                0x64 => Placement::Pinned,
                0x65 => Placement::Group(Id(0x91)),
                _ => Placement::Ungrouped,
            },
            kind,
            view,
        })
    };
    let records = [
        Record::Session(default.clone()),
        Record::Session(folder),
        tab(
            0x61,
            0,
            TabKind::Named {
                path: "/tmp/file.txt".into(),
                diagnostic: String::new(),
            },
            Some(SavedView {
                binding: Binding::Named(NamedVersion {
                    device: 1,
                    inode: 2,
                    len: 3,
                    modified: (4, 5),
                    changed: (6, 7),
                }),
                view: View::default(),
            }),
        ),
        tab(
            0x62,
            1,
            TabKind::Scratch {
                content: 2,
                creator: Id(0x71),
                object: Id(0x72),
                len: 4,
                format: Format::default(),
                recovery: false,
                diagnostic: String::new(),
            },
            Some(SavedView {
                binding: Binding::Scratch(2),
                view: View::default(),
            }),
        ),
        tab(
            0x63,
            2,
            TabKind::Stream {
                owner: Id(0x73),
                source: StreamSource::Remote,
                label: "example.com".into(),
                remote: Some(Box::new(RemoteRow {
                    url: "https://example.com/".into(),
                    cache: Some(RemoteCache {
                        creator: Id(0x74),
                        object: Id(0x75),
                        len: 9,
                        details: RemoteDetails {
                            saved: 1,
                            final_url: "https://example.com/".into(),
                            content_type: Some("text/plain".into()),
                            etag: Some("\"e\"".into()),
                            last_modified: None,
                        },
                    }),
                })),
            },
            None,
        ),
        tab(
            0x64,
            3,
            TabKind::Named {
                path: "/tmp/pinned.txt".into(),
                diagnostic: String::new(),
            },
            None,
        ),
        tab(
            0x65,
            4,
            TabKind::Stream {
                owner: Id(0x73),
                source: StreamSource::Follow,
                label: "grouped.log".into(),
                remote: None,
            },
            None,
        ),
        Record::Group(Group {
            id: Id(0x91),
            session: default.id,
            created: 2,
            name: "Docs".into(),
            color: 3,
            collapsed: true,
        }),
        Record::Receipt(Receipt {
            instance: Id(0x81),
            request: Id(0x82),
            generation: 2,
        }),
    ];
    publish(options, 2, records.into_iter().map(Ok))
        .unwrap()
        .confirmed()
        .unwrap();
    fs::read(&path).unwrap()
}

/// F10: every truncation and every single-byte change of a catalog with
/// each record kind is either refused or read; nothing panics. A catalog that
/// is refused stays as it is. One that is read has the same rows after a start
/// and a quit, except for the receipt of an Instance that no longer runs.
#[test]
fn catalog_corruption_sweep_never_panics_or_rewrites() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let bytes = every_kind(&options);
    let path = options.root.join("catalog");
    let check = |contents: &[u8], case: &str| {
        fs::write(&path, contents).unwrap();
        let read = std::panic::catch_unwind(|| {
            if let Ok(rows) = Reader::open(&path) {
                rows.for_each(drop);
            }
            let _ = audit::validate(&path);
        });
        assert!(read.is_ok(), "reading panicked for {case}");
        let rows = || {
            let rows = Reader::open(&path).unwrap();
            let generation = rows.generation;
            let rows = rows.map(Result::unwrap);
            let rows = rows.filter(|row| !matches!(row, Record::Receipt(_)));
            (generation, rows.collect::<Vec<_>>())
        };
        match Registry::open(options.clone()) {
            Err(_) => assert!(fs::read(&path).unwrap() == contents, "{case} was rewritten"),
            Ok(registry) => {
                drop(registry);
                let after = rows();
                fs::write(&path, contents).unwrap();
                assert_eq!(after, rows(), "{case} was changed");
            }
        }
    };
    for cut in 0..bytes.len() {
        let case = format!("a cut at {cut}");
        check(&bytes[..cut], &case);
        assert!(
            Registry::open(options.clone()).is_err(),
            "{case} was accepted"
        );
    }
    for at in 0..bytes.len() {
        let mut flipped = bytes.clone();
        flipped[at] ^= 0xff;
        check(&flipped, &format!("byte {at} flipped"));
    }
    // A header that claims more records than the file can hold is refused
    // before any record is read.
    let mut counted = bytes.clone();
    counted[16..24].copy_from_slice(&u64::MAX.to_le_bytes());
    fs::write(&path, &counted).unwrap();
    assert_eq!(
        Reader::open(&path).err().unwrap().to_string(),
        "Invalid session catalog header"
    );
    fs::write(&path, &bytes).unwrap();
    assert_eq!(audit::validate(&path).unwrap(), 2);
}

/// F7: the startup sweep removes half-written scratch objects of a window
/// that has exited, and keeps those of a window still running.
#[test]
fn startup_sweep_removes_dead_stages_and_keeps_live_peer_stages() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let live = Registry::open(options.clone()).unwrap();
    let objects = options.root.join("objects");
    let dead = objects.join(format!("session-object-stage-{:032x}-abc", 0xdeadu128));
    let running = objects.join(format!(
        "session-object-stage-{:032x}-abc",
        live.instance().0
    ));
    fs::write(&dead, b"abandoned").unwrap();
    fs::write(&running, b"in progress").unwrap();
    drop(Registry::open(options.clone()).unwrap());
    assert!(!dead.exists(), "an exited window's stage survived");
    assert_eq!(fs::read(&running).unwrap(), b"in progress");
    drop(live);
    drop(Registry::open(options.clone()).unwrap());
    assert!(!running.exists(), "the stage outlived its window");
}

/// F10: migration marks a legacy scratch whose object changed length or
/// cannot be opened for Recovery with the reason, and refuses an incomplete
/// legacy catalog without changing it.
#[test]
fn migration_reports_changed_or_unreadable_objects_and_refuses_incomplete_catalogs() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let mut old = Store::open(options.clone()).unwrap();
    let grown = checkpoint(&mut old, "grown", 0, true);
    let unreadable = checkpoint(&mut old, "unreadable", 1, false);
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(old.object_path(&grown))
        .unwrap();
    file.write_all(b"!").unwrap();
    fs::remove_file(old.object_path(&unreadable)).unwrap();
    fs::create_dir(old.object_path(&unreadable)).unwrap();
    drop(old);
    let path = options.root.join("catalog");
    let legacy = fs::read(&path).unwrap();
    fs::write(&path, &legacy[..legacy.len() - 1]).unwrap();
    let error = upgrade(&options).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Incomplete recovery catalog; existing data retained"
    );
    assert_eq!(fs::read(&path).unwrap(), &legacy[..legacy.len() - 1]);
    fs::write(&path, &legacy).unwrap();
    upgrade(&options).unwrap();
    let diagnostics: Vec<_> = Reader::open(&path)
        .unwrap()
        .filter_map(|row| match row.unwrap() {
            Record::Tab(Tab {
                kind:
                    TabKind::Scratch {
                        recovery,
                        diagnostic,
                        ..
                    },
                ..
            }) => Some((recovery, diagnostic)),
            _ => None,
        })
        .collect();
    assert_eq!(diagnostics.len(), 2);
    assert_eq!(
        diagnostics[0],
        (
            true,
            "Cannot open scratch object: Scratch object length changed".into()
        )
    );
    assert!(diagnostics[1].0);
    assert!(
        diagnostics[1].1.starts_with("Cannot open scratch object: "),
        "{}",
        diagnostics[1].1
    );
}

/// F11: a profile whose directories or catalog are not private to this
/// user is refused before anything is read or written, and neither the
/// modes nor the bytes (nor a symlink's target) are changed. These are
/// mode and type checks, so they also hold for root.
#[test]
fn non_private_profile_parts_are_refused_and_left_unchanged() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    drop(Registry::open(options.clone()).unwrap());
    let mode = |path: &Path| fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777;
    let refused = |expected: io::ErrorKind, message: &str| {
        let error = Registry::open(options.clone()).err().expect("refused");
        assert_eq!(error.kind(), expected, "{error}");
        assert!(error.to_string().contains(message), "{error}");
    };

    for directory in [options.root.clone(), options.root.join("objects")] {
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
        refused(
            io::ErrorKind::PermissionDenied,
            "must be owned by this user with mode 0700",
        );
        assert_eq!(mode(&directory), 0o755, "the mode was repaired");
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    }

    let catalog = options.root.join("catalog");
    let bytes = fs::read(&catalog).unwrap();
    fs::set_permissions(&catalog, fs::Permissions::from_mode(0o644)).unwrap();
    refused(
        io::ErrorKind::InvalidData,
        "Recovery metadata must be a private regular file",
    );
    assert_eq!(mode(&catalog), 0o644);
    assert_eq!(fs::read(&catalog).unwrap(), bytes);
    fs::set_permissions(&catalog, fs::Permissions::from_mode(0o600)).unwrap();

    // A catalog that is a symlink is never followed, even to a private file.
    let target = fixture.path().join("elsewhere");
    fs::rename(&catalog, &target).unwrap();
    symlink(&target, &catalog).unwrap();
    let error = Registry::open(options.clone()).err().expect("refused");
    assert_eq!(error.raw_os_error(), Some(nix::libc::ELOOP), "{error}");
    assert!(
        fs::symlink_metadata(&catalog)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(&target).unwrap(), bytes);
    fs::remove_file(&catalog).unwrap();
    fs::rename(&target, &catalog).unwrap();

    // An objects directory replaced by a symlink to a private directory.
    let objects = options.root.join("objects");
    let moved = fixture.path().join("objects-elsewhere");
    fs::rename(&objects, &moved).unwrap();
    symlink(&moved, &objects).unwrap();
    refused(
        io::ErrorKind::PermissionDenied,
        "must be owned by this user with mode 0700",
    );
    assert!(
        fs::symlink_metadata(&objects)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    fs::remove_file(&objects).unwrap();
    fs::rename(&moved, &objects).unwrap();
    drop(Registry::open(options.clone()).unwrap());
    assert_eq!(fs::read(&catalog).unwrap(), bytes);
}

/// Parks the thread that reaches `point` once armed, after leaving a
/// marker. A directory sync is only the post-rename one: the registry also
/// syncs the directory before it publishes.
#[derive(Debug)]
struct ProfileCrashGate {
    point: IoPoint,
    armed: std::sync::atomic::AtomicBool,
    renamed: std::sync::atomic::AtomicBool,
    marker: PathBuf,
}

impl crate::document::FaultInjector for ProfileCrashGate {
    fn check(&self, point: IoPoint) -> io::Result<()> {
        use std::sync::atomic::Ordering;
        if !self.armed.load(Ordering::Acquire) {
            return Ok(());
        }
        if point == IoPoint::Publish {
            self.renamed.store(true, Ordering::Release);
        }
        if point == self.point
            && (point != IoPoint::DirectorySync || self.renamed.load(Ordering::Acquire))
        {
            fs::write(&self.marker, b"blocked at checkpoint boundary")?;
            loop {
                std::thread::park();
            }
        }
        Ok(())
    }
}

/// A scratch object holding `text`, prepared by `registry`'s writer.
fn scratch_object(registry: &Registry, text: &str) -> registry::ScratchCheckpoint {
    let mut document = Document::new(OpenOptions::default()).unwrap();
    let cancel = Cancellation::default();
    document
        .apply(
            document.revision(),
            [Edit {
                range: TextRange::new(0, 0).unwrap(),
                text,
            }],
            &cancel,
        )
        .unwrap();
    registry
        .writer()
        .prepare(Some(&document.snapshot().unwrap()), &cancel)
        .unwrap()
}

/// Test-only child for F5: publishes scratch "complete A" through the
/// production Registry and ObjectWriter, then parks inside the checkpoint
/// to "complete B" at the requested I/O point. Without the isolated test
/// variables it does nothing.
#[test]
fn profile_crash_checkpoint_child() {
    use registry::{NewTab, TabAuthority, TabChange};
    let Some(root) = std::env::var_os("EDE_PROFILE_CRASH_ROOT") else {
        return;
    };
    let root = PathBuf::from(root);
    let point = match std::env::var("EDE_PROFILE_CRASH_POINT").unwrap().as_str() {
        "write" => IoPoint::Write,
        "sync" => IoPoint::Sync,
        "publish" => IoPoint::Publish,
        "journal" => IoPoint::JournalSync,
        // The catalog is put to rest, before and after it is replaced.
        "stage" => IoPoint::Publish,
        "quit" => IoPoint::DirectorySync,
        _ => panic!("invalid test-only crash point"),
    };
    let gate = Arc::new(ProfileCrashGate {
        point,
        armed: Default::default(),
        renamed: Default::default(),
        marker: root.join("blocked"),
    });
    let mut registry = Registry::open(Options {
        faults: Some(gate.clone()),
        ..options(&root)
    })
    .unwrap();
    let session = registry.page(None).unwrap()[0].id;
    let object = scratch_object(&registry, "complete A");
    let row = crate::recovery::profile::transact_tab(
        &mut registry,
        TabChange::Add {
            session,
            id: Id::fresh().unwrap(),
            kind: NewTab::Scratch(object, View::default()),
        },
    )
    .unwrap();
    let TabKind::Scratch { content, .. } = row.kind else {
        panic!("a scratch row")
    };
    let at = TabAuthority::from(&row);
    registry
        .claim(at, Some(content), registry::Work::Dirty)
        .unwrap();
    let arm = || gate.armed.store(true, std::sync::atomic::Ordering::Release);
    let quit = std::env::var("EDE_PROFILE_CRASH_POINT").unwrap() == "stage";
    if !quit {
        arm();
    }
    let object = scratch_object(&registry, "complete B");
    crate::recovery::profile::transact_tab(
        &mut registry,
        TabChange::Checkpoint {
            at,
            base: content,
            object: Some(object),
            view: View::default(),
        },
    )
    .unwrap();
    if quit {
        arm();
    }
    drop(registry);
    panic!("the parent must terminate the blocked checkpoint");
}

/// Kill and reap a crash child if a parent-side assertion fails.
struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// F5: a window killed at any boundary of a profile scratch checkpoint
/// leaves a complete catalog holding either the old or the new text, whose
/// object exists, and the next open removes every stage the crash left.
#[test]
fn profile_process_death_during_checkpoint_keeps_a_complete_catalog() {
    for point in ["write", "sync", "publish", "journal", "stage", "quit"] {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        // The killed child cannot remove its document working directories,
        // so they go in a directory this test removes.
        let scratch = tempfile::tempdir().unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "recovery::catalog::tests::profile_crash_checkpoint_child",
                "--nocapture",
            ])
            .env("TMPDIR", scratch.path())
            .env("EDE_PROFILE_CRASH_ROOT", root)
            .env("EDE_PROFILE_CRASH_POINT", point)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut child = KillOnDrop(child);
        let deadline = crate::test_support::deadline();
        while !root.join("blocked").try_exists().unwrap() {
            assert!(
                child.0.try_wait().unwrap().is_none(),
                "the checkpoint child stopped before {point}"
            );
            assert!(
                std::time::Instant::now() < deadline,
                "the checkpoint never reached {point}"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        child.0.kill().unwrap();
        assert!(!child.0.wait().unwrap().success());

        let options = options(root);
        let registry = Registry::open(options.clone()).unwrap();
        let view = registry.snapshot(None, None).unwrap().unwrap();
        assert_eq!(view.tabs.len(), 1, "{point}: {:?}", view.tabs);
        let row = &view.tabs[0];
        let TabKind::Scratch { content, .. } = row.kind else {
            panic!("{point}: not a scratch row")
        };
        let (mut file, object) = registry
            .pin_scratch(registry::TabAuthority::from(row), content)
            .unwrap();
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        let expected = if matches!(point, "journal" | "stage" | "quit") {
            "complete B"
        } else {
            "complete A"
        };
        assert_eq!(text, expected, "{point}");
        let leftovers = |directory: &Path, prefix: &str| {
            fs::read_dir(directory)
                .unwrap()
                .filter_map(|entry| entry.unwrap().file_name().into_string().ok())
                .filter(|name| name.starts_with(prefix))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            leftovers(&options.root, "sessions-catalog-stage-"),
            Vec::<String>::new(),
            "{point}"
        );
        assert_eq!(
            leftovers(&options.root.join("objects"), "session-object-stage-"),
            Vec::<String>::new(),
            "{point}"
        );
        // Only the published object remains: an unpublished one is reclaimed.
        assert_eq!(
            leftovers(&options.root.join("objects"), ""),
            [object.file_name().unwrap().to_str().unwrap()],
            "{point}"
        );
    }
}

/// Holds every thread that reaches one point until the test lets go of it.
#[derive(Debug)]
struct Held {
    point: IoPoint,
    reached: std::sync::mpsc::SyncSender<()>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Held {
    /// The fault to give a registry, what tells that `point` was reached,
    /// and what to drop to let the thread go on.
    fn at(
        point: IoPoint,
    ) -> (
        std::sync::Arc<Self>,
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (reached, observed) = std::sync::mpsc::sync_channel(1);
        let (hold, release) = std::sync::mpsc::channel();
        let held = Self {
            point,
            reached,
            release: std::sync::Mutex::new(release),
        };
        (std::sync::Arc::new(held), observed, hold)
    }
}

impl crate::document::FaultInjector for Held {
    fn check(&self, point: IoPoint) -> io::Result<()> {
        if point == self.point {
            let _ = self.reached.try_send(());
            // An error means that the test let go. A test that failed before
            // it could must not hang on a registry it drops.
            let wait = crate::test_support::timeout() * 2;
            let _ = self.release.lock().unwrap().recv_timeout(wait);
        }
        Ok(())
    }
}

/// Refuses one operation.
#[derive(Debug)]
struct Refused(IoPoint);

impl crate::document::FaultInjector for Refused {
    fn check(&self, point: IoPoint) -> io::Result<()> {
        if point == self.0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }
}

/// Run `work` on another thread and fail when it does not end in time, so
/// that a lock held by mistake shows as a failure instead of a hang.
fn in_time<T: Send + 'static>(what: &str, work: impl FnOnce() -> T + Send + 'static) -> T {
    let (done, result) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(work());
    });
    result
        .recv_timeout(crate::test_support::timeout())
        .unwrap_or_else(|_| panic!("{what} had to wait"))
}

/// Wait until `folder` is gone.
fn expect_removed(folder: &Path) {
    let deadline = crate::test_support::deadline();
    while folder.symlink_metadata().is_ok() {
        assert!(
            std::time::Instant::now() < deadline,
            "{} stayed",
            folder.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// The folder of an Instance that was killed with two documents open, one of
/// them with a file that has another name than ede's.
fn dead_instance(options: &Options) -> PathBuf {
    let folder = options
        .root
        .join("instances")
        .join(format!("{:032x}", Id::fresh().unwrap().0));
    for document in ["ede-aaaaaa", "ede-bbbbbb/deeper"] {
        let document = folder.join("work").join(document);
        fs::create_dir_all(&document).unwrap();
        fs::write(document.join("text"), "left behind").unwrap();
    }
    for name in ["lease", "state"] {
        private_open(&folder.join(name), true).unwrap();
    }
    folder
}

/// An Instance gets a folder for its working files that only the user can
/// enter. It takes the folder and everything in it along when it ends.
#[test]
fn an_instance_has_a_private_work_folder_until_it_ends() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let registry = Registry::open(options.clone()).unwrap();
    let work = registry.work();
    let instances = options.root.join("instances");
    assert_eq!(work.file_name().unwrap(), "work");
    assert_eq!(work.parent().unwrap().parent().unwrap(), instances);
    let mode = fs::metadata(&work).unwrap().permissions().mode();
    assert_eq!(mode & 0o7777, 0o700);
    fs::create_dir(work.join("ede-aaaaaa")).unwrap();
    fs::write(work.join("ede-aaaaaa/text"), "open").unwrap();
    drop(registry);
    assert_eq!(fs::read_dir(&instances).unwrap().count(), 0);
}

/// A start removes the folders of dead Instances, also one whose removal was
/// interrupted after its lease was gone. It leaves a running Instance's alone.
#[test]
fn a_start_removes_the_work_folders_of_dead_instances_only() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let running = Registry::open(options.clone()).unwrap();
    let text = running.work().join("text");
    fs::write(&text, "in use").unwrap();
    let dead = dead_instance(&options);
    let interrupted = dead_instance(&options);
    fs::remove_file(interrupted.join("state")).unwrap();
    fs::remove_file(interrupted.join("lease")).unwrap();
    let next = Registry::open(options.clone()).unwrap();
    expect_removed(&dead);
    expect_removed(&interrupted);
    assert_eq!(fs::read(&text).unwrap(), b"in use");
    drop(next);
    assert_eq!(fs::read(&text).unwrap(), b"in use");
    let mut left = fs::read_dir(options.root.join("instances")).unwrap();
    assert_eq!(
        left.next().unwrap().unwrap().path(),
        running.work().parent().unwrap()
    );
    assert!(left.next().is_none());
}

/// A link in a dead Instance's folder is removed, and what it leads to stays.
#[test]
fn removing_a_work_folder_does_not_follow_links() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    drop(Registry::open(options.clone()).unwrap());
    let outside = fixture.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("precious"), "keep").unwrap();
    let inner = dead_instance(&options);
    std::os::unix::fs::symlink(&outside, inner.join("work/ede-aaaaaa/link")).unwrap();
    std::os::unix::fs::symlink(outside.join("precious"), inner.join("work/file")).unwrap();
    let whole = dead_instance(&options);
    fs::remove_dir_all(whole.join("work")).unwrap();
    std::os::unix::fs::symlink(&outside, whole.join("work")).unwrap();
    let next = Registry::open(options.clone()).unwrap();
    expect_removed(&inner);
    expect_removed(&whole);
    std::os::unix::fs::symlink(&outside, next.work().join("link")).unwrap();
    let own = next.work();
    drop(next);
    assert!(!own.exists());
    assert_eq!(fs::read(outside.join("precious")).unwrap(), b"keep");
}

/// Removing what a dead Instance left can take long. Meanwhile the start that
/// does it goes on, and other Instances can change the catalog.
#[test]
fn removing_a_dead_work_folder_holds_nobody_up() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let mut running = Registry::open(options.clone()).unwrap();
    let dead = dead_instance(&options);
    let (held, reached, hold) = Held::at(IoPoint::WorkRemoval);
    let faults = Options {
        faults: Some(held),
        ..options.clone()
    };
    let mut starting = in_time("a start", move || Registry::open(faults).unwrap());
    reached
        .recv_timeout(crate::test_support::timeout())
        .expect("the dead Instance's folder is removed in the background");
    assert!(dead.join("work").exists());
    let created = |registry: &mut Registry, name: &str| {
        crate::recovery::profile::create_session(registry, name.into(), None, None).unwrap()
    };
    in_time("the started Instance", move || {
        created(&mut starting, "from the start");
        // Its own exit removes its own folder, which the test holds as well.
        std::mem::forget(starting);
    });
    in_time("another Instance", move || {
        created(&mut running, "from another");
    });
    assert!(dead.join("work").exists());
    drop(hold);
    expect_removed(&dead);
}

/// An Instance with much to remove at its end does not hold others up.
#[test]
fn an_ending_instance_removes_its_work_without_the_registry() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let mut running = Registry::open(options.clone()).unwrap();
    let (held, reached, hold) = Held::at(IoPoint::WorkRemoval);
    let ending = Registry::open(Options {
        faults: Some(held),
        ..options.clone()
    })
    .unwrap();
    let folder = ending.work().parent().unwrap().to_owned();
    fs::write(folder.join("work/text"), "large").unwrap();
    let exit = std::thread::spawn(move || drop(ending));
    reached
        .recv_timeout(crate::test_support::timeout())
        .expect("an ending Instance removes its folder");
    // It still counts as running, so nobody else touches its folder.
    let started = {
        let options = options.clone();
        in_time("a start", move || Registry::open(options).unwrap())
    };
    in_time("another Instance", move || {
        crate::recovery::profile::create_session(&mut running, "from another".into(), None, None)
            .unwrap();
    });
    assert_eq!(fs::read(folder.join("work/text")).unwrap(), b"large");
    drop(hold);
    exit.join().unwrap();
    assert!(!folder.exists());
    drop(started);
}

/// The ssh folder of an Instance goes with it, in the profile and outside it:
/// when it ends, and at the next start when it was killed, whether or not it
/// left working files as well.
#[test]
fn an_ssh_folder_goes_with_its_instance() {
    use crate::{ssh::folder::Folder, working_folder::WorkingFolder};
    let fixture = tempfile::Builder::new()
        .prefix("e")
        .tempdir_in("/tmp")
        .unwrap();
    let outside = fixture.path().join("out");
    fs::create_dir(&outside).unwrap();
    // In this profile the ssh folder has a short path, in the next a long one.
    for (profile, inside) in [("p", true), ("a-profile-with-a-long-path", false)] {
        let options = options(&fixture.path().join(profile));
        let used = |work: PathBuf| {
            let folder = Folder::within(WorkingFolder::at(work), None, &outside);
            fs::write(folder.ready().unwrap().join("socket"), "").unwrap();
            assert_eq!(fs::read_dir(&outside).unwrap().count() == 0, inside);
        };
        let registry = Registry::open(options.clone()).unwrap();
        used(registry.work());
        drop(registry);
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

        let dead = dead_instance(&options);
        used(dead.join("work"));
        let _next = Registry::open(options.clone()).unwrap();
        expect_removed(&dead);
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

        let dead = dead_instance(&options);
        used(dead.join("work"));
        fs::remove_dir_all(dead.join("work")).unwrap();
        let _next = Registry::open(options).unwrap();
        assert!(!dead.exists());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    }
}

/// ede 0.4 removes `state` and `lease` of a dead Instance and then the folder
/// if it is empty, which it no longer is. The next start removes the rest.
#[test]
fn a_start_finishes_what_an_older_ede_left_of_a_dead_instance() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    drop(Registry::open(options.clone()).unwrap());
    let dead = dead_instance(&options);
    fs::remove_file(dead.join("state")).unwrap();
    fs::remove_file(dead.join("lease")).unwrap();
    assert!(fs::remove_dir(&dead).is_err());
    let _next = Registry::open(options).unwrap();
    expect_removed(&dead);
}

/// Without a folder for its working files ede does not start. The catalog
/// stays as it was, and the next start removes the half-made Instance.
#[test]
fn a_start_without_a_work_folder_is_refused() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    drop(Registry::open(options.clone()).unwrap());
    let catalog = fs::read(options.root.join("catalog")).unwrap();
    let refused = Registry::open(Options {
        faults: Some(std::sync::Arc::new(Refused(IoPoint::WorkFolder))),
        ..options.clone()
    });
    assert_eq!(
        refused.err().expect("the start is refused").kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(fs::read(options.root.join("catalog")).unwrap(), catalog);
    let instances = options.root.join("instances");
    let half_made = fs::read_dir(&instances).unwrap().next().unwrap().unwrap();
    let _next = Registry::open(options).unwrap();
    expect_removed(&half_made.path());
}
