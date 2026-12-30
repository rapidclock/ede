//! Edits that were not saved when ede ended (see [`Kept`]).
//!
//! The texts of those that are kept at Quit are prepared on a worker, outside of
//! the registry lock, as those of scratches are.
//! [`TabChange::Keep`](super::TabChange::Keep) puts them on the tab's row, which has
//! the two or three files from then on, and
//! [`TabChange::EndKept`](super::TabChange::EndKept) takes them off.

use super::{
    ObjectWriter, Records, Registry, ScratchCheckpoint, Tab, TabAuthority, instance_directory,
    invalid, maintenance, tabs,
};
use crate::{
    document::{Cancellation, KeptEdits, KeptTexts, Noted, StoredText},
    recovery::{
        Id,
        catalog::{Kept, KeptIn, Stored, TabKind},
        private_open,
    },
};
use std::{fs, io};

/// The texts of kept edits in the recovery store, synced and without a row yet.
pub(crate) struct KeptCheckpoint {
    base: ScratchCheckpoint,
    text: ScratchCheckpoint,
    cut: Option<ScratchCheckpoint>,
    noted: Noted,
}

/// Kept edits as the catalog has them, with their files open: the base, the
/// text and the text of the save that was cut off.
pub(crate) struct PinnedKept {
    pub(crate) kept: Kept,
    pub(crate) texts: io::Result<KeptTexts>,
}

/// Which of several kept edits, as a tab can get others later.
pub(crate) type KeptId = Id;

impl Kept {
    /// Every checkpoint gets a new object, so its text tells them apart. Edits that
    /// were left behind have a number of their own.
    pub(crate) fn id(&self) -> KeptId {
        match &self.texts {
            KeptIn::Stored { text, .. } => text.object,
            KeptIn::Left(left) => left.id,
        }
    }
}

impl KeptCheckpoint {
    /// What the edits are known by once they are on a row.
    pub(crate) fn id(&self) -> KeptId {
        self.text.object
    }
}

impl ObjectWriter {
    /// Write the texts of kept edits. When one can not be written, none of
    /// them is left.
    pub(crate) fn prepare_kept(
        &self,
        edits: KeptEdits,
        cancel: &Cancellation,
    ) -> io::Result<KeptCheckpoint> {
        let KeptEdits {
            base,
            text,
            cut,
            noted,
        } = edits;
        Ok(KeptCheckpoint {
            base: self.prepare(Some(&base), cancel)?,
            text: self.prepare(Some(&text), cancel)?,
            cut: cut
                .map(|cut| self.prepare(Some(&cut), cancel))
                .transpose()?,
            noted,
        })
    }
}

fn gone() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "The tab has no such kept edits")
}

impl Registry {
    /// The kept edits of a tab, with their files. A file stays readable while
    /// another window ends them.
    pub(crate) fn pin_kept(&self, at: TabAuthority) -> io::Result<PinnedKept> {
        let catalog = self.catalog.verify()?;
        let tab = tabs::require_tab(catalog.records(), at)?;
        let kept = tab.kind.kept().ok_or_else(gone)?.clone();
        let open = |text: Stored| {
            let path = self.options.object_path(text.creator, text.object);
            Ok::<_, io::Error>(StoredText {
                file: private_open(&path, false)?,
                len: text.len,
                check: text.check,
            })
        };
        let texts = match &kept.texts {
            KeptIn::Stored { base, text, cut } => (|| {
                Ok(KeptTexts::Stored(
                    open(*base)?,
                    open(*text)?,
                    cut.map(open).transpose()?,
                ))
            })(),
            KeptIn::Left(left) => {
                let instances = self.options.root.join("instances");
                let work = maintenance::work_folder(&instance_directory(&instances, left.instance));
                left.texts.open(&work).map(KeptTexts::Left)
            }
        };
        Ok(PinnedKept { kept, texts })
    }

    /// The row `at` with these edits. Those that it had are replaced when they
    /// are among those that this Instance has in its own text. Those of another
    /// window are not in the new ones and would be lost.
    pub(super) fn with_kept(
        &self,
        rows: &Records,
        at: TabAuthority,
        edits: KeptCheckpoint,
        own: &[KeptId],
    ) -> io::Result<Tab> {
        let mut tab = tabs::require_tab(rows, at)?.clone();
        if rows.server(tab.session).is_none() {
            return Err(invalid("Only edits to a file on a server are kept"));
        }
        let TabKind::Named { kept, .. } = &mut tab.kind else {
            return Err(tabs::stale_tab());
        };
        if kept.as_ref().is_some_and(|kept| !own.contains(&kept.id())) {
            return Err(io::Error::other(
                "Another window has kept edits to this file already",
            ));
        }
        let KeptCheckpoint {
            base,
            text,
            cut,
            noted,
        } = edits;
        let format = text.format;
        let mut stored = Vec::new();
        let installed = [Some(base), Some(text), cut]
            .into_iter()
            .flatten()
            .try_for_each(|checkpoint| {
                let (len, check) = (checkpoint.len, checkpoint.check);
                stored.push(Stored {
                    creator: self.instance,
                    object: self.persist(checkpoint)?,
                    len,
                    check,
                });
                Ok(())
            })
            .and_then(|()| self.sync_objects());
        if let Err(error) = installed {
            for text in stored {
                let _ = fs::remove_file(self.options.object_path(text.creator, text.object));
            }
            return Err(error);
        }
        *kept = Some(Box::new(Kept {
            texts: KeptIn::Stored {
                base: stored[0],
                text: stored[1],
                cut: stored.get(2).copied(),
            },
            format,
            noted,
        }));
        Ok(tab)
    }

    /// The row `at` without its kept edits, if those are among `ended`.
    pub(super) fn without_kept(
        rows: &Records,
        at: TabAuthority,
        ended: &[KeptId],
    ) -> io::Result<Tab> {
        let mut tab = tabs::require_tab(rows, at)?.clone();
        match &mut tab.kind {
            TabKind::Named { kept, .. }
                if kept.as_ref().is_some_and(|kept| ended.contains(&kept.id())) =>
            {
                *kept = None;
                Ok(tab)
            }
            _ => Err(gone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        document::{
            Document, Edit, FaultInjector, Format, IoPoint, OpenOptions, Snapshot, TextRange,
        },
        recovery::{
            Options,
            catalog::{
                Placement, Reader, Record, codec, publish,
                registry::{
                    Approved, Change, CloseBatch, MoveBatch, MoveItem, NewTab, TabChange,
                    closing::tests::{create, named, options},
                },
            },
            profile::{create_session, transact, transact_tab},
        },
        ssh::address::{Kind, Server},
    };
    use std::{
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        sync::{Arc, Mutex},
    };

    const FILE: &str = "/srv/app.conf";

    fn web1() -> Server {
        Server {
            name: "web1".into(),
            user: None,
            port: None,
            kind: Kind::Other,
        }
    }

    fn noted() -> Noted {
        Noted {
            resolved: "/srv/real.conf".into(),
            moved: false,
            len: 4,
            modified: -1,
            mode: 0o100640,
            owner: (1000, u32::MAX),
            here: None,
        }
    }

    fn snapshot(text: &str) -> Snapshot {
        let mut document = Document::new(OpenOptions::default()).unwrap();
        let range = TextRange::new(0, 0).unwrap();
        let edit = [Edit { range, text }];
        let cancel = Cancellation::default();
        document.apply(document.revision(), edit, &cancel).unwrap();
        document.snapshot().unwrap()
    }

    fn edits(base: &str, text: &str, cut: Option<&str>) -> KeptEdits {
        KeptEdits {
            base: snapshot(base),
            text: snapshot(text),
            cut: cut.map(snapshot),
            noted: noted(),
        }
    }

    /// A profile with a tab of a file on a server.
    struct Work {
        _folder: tempfile::TempDir,
        options: Options,
        registry: Registry,
        tab: Tab,
    }

    impl Work {
        fn new() -> Self {
            let folder = tempfile::tempdir().unwrap();
            let options = options(folder.path());
            let mut registry = Registry::open(options.clone()).unwrap();
            let session = create_session(&mut registry, String::new(), None, Some(web1())).unwrap();
            let tab = named(&mut registry, session, Path::new(FILE));
            Self {
                _folder: folder,
                options,
                registry,
                tab,
            }
        }

        fn at(&self) -> TabAuthority {
            TabAuthority::from(&self.tab)
        }

        fn keep(&mut self, edits: KeptEdits, restored: Option<KeptId>) -> io::Result<Kept> {
            let cancel = Cancellation::default();
            let edits = self.registry.writer().prepare_kept(edits, &cancel)?;
            let change = TabChange::Keep {
                at: self.at(),
                edits: Box::new(edits),
                own: restored.into_iter().collect(),
            };
            self.tab = transact_tab(&mut self.registry, change)?;
            Ok(self.kept().unwrap())
        }

        fn end(&mut self, ended: KeptId) -> io::Result<()> {
            let at = self.at();
            let ended = TabChange::EndKept {
                at,
                ended: vec![ended],
            };
            transact_tab(&mut self.registry, ended).map(drop)
        }

        /// What the catalog has, not what this window knows.
        fn kept(&self) -> Option<Kept> {
            let rows = self.registry.saved();
            rows.tab(self.tab.id)?.kind.kept().cloned()
        }

        /// The texts in the recovery store, by the names of their files.
        fn stored(&self) -> Vec<String> {
            let objects = fs::read_dir(self.options.root.join("objects")).unwrap();
            let mut texts: Vec<_> = objects
                .map(|object| fs::read_to_string(object.unwrap().path()).unwrap())
                .collect();
            texts.sort();
            texts
        }
    }

    /// C14: a row with kept edits comes back from its bytes as it was.
    #[test]
    fn kept_edits_round_trip() {
        let stored = |object, len| Stored {
            creator: Id(7),
            object: Id(object),
            len,
            check: 0xcbf4_3926,
        };
        for cut in [None, Some(stored(12, u64::MAX))] {
            for bom in [false, true] {
                let record = Record::Tab(Tab {
                    id: Id(1),
                    session: Id(2),
                    order: 3,
                    membership: 4,
                    placement: Placement::Pinned,
                    kind: TabKind::Named {
                        path: FILE.into(),
                        diagnostic: String::new(),
                        kept: Some(Box::new(Kept {
                            texts: KeptIn::Stored {
                                base: stored(10, 0),
                                text: stored(11, 5),
                                cut,
                            },
                            format: Format {
                                bom,
                                ..Format::default()
                            },
                            noted: noted(),
                        })),
                    },
                    view: None,
                });
                let mut bytes = Vec::new();
                codec::write_record(&mut bytes, record.clone()).unwrap();
                assert_eq!(codec::read_payload(&bytes[4..]).unwrap(), record);
                // The kind of the tab follows its numbers and the placement.
                assert_eq!(bytes[4 + 3 + 2 * 16 + 2 * 8], 5);
                for end in 4..bytes.len() - 1 {
                    assert!(codec::read_payload(&bytes[4..end]).is_err());
                }
            }
        }
    }

    /// Records the steps that make a change durable.
    #[derive(Debug, Default)]
    struct Steps(Mutex<Vec<IoPoint>>);

    impl FaultInjector for Steps {
        fn check(&self, point: IoPoint) -> io::Result<()> {
            if matches!(
                point,
                IoPoint::Sync | IoPoint::DirectorySync | IoPoint::JournalSync
            ) {
                self.0.lock().unwrap().push(point);
            }
            Ok(())
        }
    }

    /// C6, C8, C10, C14: kept edits are two or three whole and private files,
    /// which are on the disk before a row names them. Newer ones take the place
    /// of the older, and all go when they end.
    #[test]
    fn kept_edits_are_stored_until_they_end() {
        let mut work = Work::new();
        let membership = work.tab.membership;
        let steps = Arc::new(Steps::default());
        work.options.faults = Some(steps.clone());
        work.registry = Registry::open(work.options.clone()).unwrap();
        steps.0.lock().unwrap().clear();
        let first = work.keep(edits("base", "text", Some("cut")), None).unwrap();
        let order = [
            IoPoint::Sync,
            IoPoint::Sync,
            IoPoint::Sync,
            // Their names in the folder.
            IoPoint::DirectorySync,
            IoPoint::JournalSync,
        ];
        assert_eq!(*steps.0.lock().unwrap(), order);
        assert_eq!(work.stored(), ["base", "cut", "text"]);
        assert_eq!(work.tab.membership, membership);
        assert_eq!(first.noted, noted());
        for text in first.stored() {
            let path = work.options.object_path(text.creator, text.object);
            let mode = fs::metadata(path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let pinned = work.registry.pin_kept(work.at()).unwrap();
        assert_eq!(pinned.kept, first);
        let KeptTexts::Stored(base, text, cut) = pinned.texts.unwrap() else {
            panic!("not in stored files");
        };
        for (stored, text) in [(base, "base"), (text, "text"), (cut.unwrap(), "cut")] {
            assert_eq!(io::read_to_string(stored.file).unwrap(), text);
            assert_eq!(stored.len, text.len() as u64);
        }

        // The next start keeps them.
        drop(std::mem::replace(
            &mut work.registry,
            Registry::open(work.options.clone()).unwrap(),
        ));
        assert_eq!(work.kept(), Some(first.clone()));
        assert_eq!(work.stored(), ["base", "cut", "text"]);

        let second = work
            .keep(edits("base", "more", None), Some(first.id()))
            .unwrap();
        assert_ne!(second.id(), first.id());
        assert_eq!(second.stored().count(), 2);
        assert_eq!(work.stored(), ["base", "more"]);

        // Those that ended already do not take the newer ones along.
        let error = work.end(first.id()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(work.kept(), Some(second.clone()));
        work.end(second.id()).unwrap();
        assert_eq!(work.kept(), None);
        assert!(work.stored().is_empty());
        let rows = work.registry.saved();
        let plain = TabKind::named(FILE.into());
        assert_eq!(rows.tab(work.tab.id).unwrap().kind, plain);
    }

    /// Edits that another window has kept are not lost by a window that does
    /// not have them.
    #[test]
    fn kept_edits_of_another_window_are_not_replaced() {
        let mut work = Work::new();
        let first = work.keep(edits("base", "text", None), None).unwrap();
        for restored in [None, Some(Id(99))] {
            let error = work.keep(edits("base", "other", None), restored);
            assert_eq!(
                error.unwrap_err().to_string(),
                "Another window has kept edits to this file already"
            );
            assert_eq!(work.kept(), Some(first.clone()));
            assert_eq!(work.stored(), ["base", "text"]);
        }
        // Nor by its Save As, which gives the tab another file.
        let kind = NewTab::Named("/srv/copy.conf".into());
        let at = work.at();
        work.tab = transact_tab(&mut work.registry, TabChange::Convert { at, kind }).unwrap();
        let mut moved = first.clone();
        moved.noted.moved = true;
        assert_eq!(work.kept(), Some(moved));
        assert_eq!(work.stored(), ["base", "text"]);
    }

    /// C14: only a tab whose file is on a server can have kept edits.
    #[test]
    fn a_tab_of_this_computer_has_no_kept_edits() {
        let mut work = Work::new();
        let kept = work.keep(edits("base", "text", None), None).unwrap();
        let local = create(&mut work.registry, "Here").id;
        work.tab = named(&mut work.registry, local, Path::new("/tmp/here"));
        let error = work.keep(edits("one", "two", None), None).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Only edits to a file on a server are kept"
        );
        assert_eq!(work.stored(), ["base", "text"]);

        // Nor does a catalog with such a row open.
        let id = work.tab.id;
        drop(work.registry);
        let path = work.options.root.join("catalog");
        let generation = Reader::open(&path).unwrap().generation + 1;
        let mut rows: Vec<_> = Reader::open(&path).unwrap().collect();
        for row in rows.iter_mut().flatten() {
            if let Record::Tab(tab) = row
                && tab.id == id
                && let TabKind::Named { kept: of_tab, .. } = &mut tab.kind
            {
                *of_tab = Some(Box::new(kept.clone()));
            }
        }
        let error = publish(&work.options, generation, rows).err().unwrap();
        assert_eq!(
            error.to_string(),
            "Session catalog has an invalid reference"
        );
    }

    /// Kept edits follow their tab: a rename of the file or of a folder in its
    /// path, a move to another session on the server, and the end of the tab.
    #[test]
    fn kept_edits_follow_their_tab() {
        let mut work = Work::new();
        let first = work.keep(edits("base", "text", None), None).unwrap();
        let spellings = vec![("/srv".into(), PathBuf::from("/data"))];
        let change = Change::RetargetPaths {
            spellings,
            server: Some(web1()),
        };
        transact(&mut work.registry, change).unwrap();
        let moved = work.kept().unwrap();
        assert_eq!(moved.id(), first.id());
        assert!(moved.noted.moved);
        assert_eq!(moved.noted.resolved, Path::new("/data/real.conf"));
        assert_eq!(work.stored(), ["base", "text"]);

        let on = Some(web1());
        let other = create_session(&mut work.registry, String::new(), None, on).unwrap();
        let membership = |registry: &Registry, id| {
            let view = registry.snapshot(Some(id), None).unwrap().unwrap();
            (id, view.session.membership)
        };
        let change = Change::Move(MoveBatch {
            source: membership(&work.registry, work.tab.session),
            destination: membership(&work.registry, other),
            items: vec![MoveItem {
                at: work.at(),
                base: None,
                checkpoint: None,
            }],
            group: None,
        });
        transact(&mut work.registry, change).unwrap();
        assert_eq!(work.kept(), Some(moved.clone()));

        // The user agrees to what they saw. Newer edits are not that.
        let approved = |work: &Work| {
            let rows = work.registry.saved();
            Approved::of(rows.tab(work.tab.id).unwrap())
        };
        let close = |work: &Work, row| {
            Change::Close(CloseBatch {
                session: membership(&work.registry, other),
                viewers: Vec::new(),
                tabs: vec![row],
                destination: None,
                checkpoints: Vec::new(),
            })
        };
        let seen = approved(&work);
        assert_eq!(seen.kept, Some(moved.id()));
        let rows = work.registry.saved();
        work.tab = rows.tab(work.tab.id).unwrap().clone();
        work.keep(edits("base", "newer", None), Some(moved.id()))
            .unwrap();
        for before in [Some(moved.id()), None] {
            let row = Approved {
                kept: before,
                ..approved(&work)
            };
            let close = close(&work, row);
            let refused = transact(&mut work.registry, close).unwrap_err();
            assert!(refused.to_string().contains("Review Close again"));
        }
        assert_eq!(work.stored(), ["base", "newer"]);
        let close = close(&work, approved(&work));
        transact(&mut work.registry, close).unwrap();
        assert!(work.stored().is_empty());

        let mut work = Work::new();
        work.keep(edits("base", "text", None), None).unwrap();
        let at = work.at();
        let remove = TabChange::Remove { at, content: None };
        transact(&mut work.registry, Change::Tab(remove)).unwrap();
        assert!(work.stored().is_empty());
    }

    /// C12: a stored file that is gone is told from the row, which stays.
    #[test]
    fn a_missing_text_is_noticed() {
        let mut work = Work::new();
        let kept = work.keep(edits("base", "text", None), None).unwrap();
        let base = kept.stored().next().unwrap();
        let path = work.options.object_path(base.creator, base.object);
        fs::remove_file(path).unwrap();
        let pinned = work.registry.pin_kept(work.at()).unwrap();
        assert_eq!(pinned.kept, kept);
        assert_eq!(pinned.texts.unwrap_err().kind(), io::ErrorKind::NotFound);
        // The profile opens for all that.
        drop(work.registry);
        let registry = Registry::open(work.options.clone()).unwrap();
        assert!(registry.pin_kept(TabAuthority::from(&work.tab)).is_ok());
    }

    /// C12: when the row can not be written, no text is left without one.
    #[test]
    fn a_failed_keep_leaves_nothing() {
        #[derive(Debug, Default)]
        struct Fails(Mutex<Option<IoPoint>>);
        impl FaultInjector for Fails {
            fn check(&self, point: IoPoint) -> io::Result<()> {
                if self.0.lock().unwrap().take_if(|at| *at == point).is_some() {
                    return Err(io::Error::other("refused"));
                }
                Ok(())
            }
        }
        let mut work = Work::new();
        let fails = Arc::new(Fails::default());
        work.options.faults = Some(fails.clone());
        work.registry = Registry::open(work.options.clone()).unwrap();
        for point in [IoPoint::Write, IoPoint::Sync, IoPoint::JournalWrite] {
            *fails.0.lock().unwrap() = Some(point);
            work.keep(edits("base", "text", None), None).unwrap_err();
            assert!(fails.0.lock().unwrap().is_none(), "{point:?}");
            assert_eq!(work.kept(), None);
            assert!(work.stored().is_empty(), "{point:?}");
        }
        work.options.reserve_bytes = u64::MAX;
        work.registry = Registry::open(work.options.clone()).unwrap();
        let error = work.keep(edits("base", "text", None), None).unwrap_err();
        assert_eq!(error.to_string(), "Insufficient recovery disk space");
        assert!(work.stored().is_empty());
    }
}
