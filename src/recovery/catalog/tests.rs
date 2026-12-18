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

/// Imported pages preserve view metadata, ordinary capacity, and failed-object references.
#[test]
fn migration_keeps_overflow_and_missing_objects_in_the_owning_session() {
    let fixture = tempfile::tempdir().unwrap();
    let options = options(fixture.path());
    let mut old = Store::open(options.clone()).unwrap();
    let count = PAGE_ENTRIES + 3;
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
        assert_eq!(recovery, order == 0 || order > crate::TAB_LIMIT);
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
            if point == IoPoint::DirectorySync && self.0.load(Ordering::Acquire) {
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
    };
    publish(
        &options,
        2,
        [Ok(Record::Session(default)), Ok(Record::Session(last))],
    )
    .unwrap()
    .confirmed()
    .unwrap();
    let path = options.root.join("catalog");
    let before = fs::read(&path).unwrap();
    let result = registry.change(
        Id::fresh().unwrap(),
        Change::Create {
            name: String::new(),
            folder: None,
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
