//! Membership and content transactions for active profile sessions.

use super::{
    Group, KeptElsewhere, Placement, Records, Registry, Session, Tab, TabUpdate, Update,
    closing::read_elsewhere,
    instance_is_live, invalid,
    kept::{KeptCheckpoint, KeptId},
    placement::session_groups,
};
use crate::{
    document::{ByteOffset, Cancellation, IoPoint, Snapshot, Unsynced},
    recovery::{
        Id, Options, View,
        catalog::{
            Binding, Check, REMOTE_CACHE_LIMIT, Record, RemoteCache, RemoteDetails, RemoteRow,
            SavedView, StreamSource, TabKind, codec, groups::DisplayOrder,
        },
        check_cancel, document_error, private_open,
    },
    ssh::address::Server,
};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
};

/// Tab identity and the specific membership revision admitted by the editor.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct TabAuthority {
    pub(crate) id: Id,
    pub(crate) session: Id,
    pub(crate) membership: u64,
}

impl From<&Tab> for TabAuthority {
    fn from(tab: &Tab) -> Self {
        Self {
            id: tab.id,
            session: tab.session,
            membership: tab.membership,
        }
    }
}

/// The visible session slice of a complete durable catalog generation.
pub(crate) struct CatalogView {
    pub(crate) generation: u64,
    pub(crate) session: Session,
    /// The session's groups in display order.
    pub(crate) groups: Vec<Group>,
    /// Its ordinary tabs in display order: pinned, by group, then the rest.
    pub(crate) tabs: Vec<Tab>,
}

/// Kind-specific metadata required to create or convert a tab.
pub(crate) enum NewTab {
    Named(PathBuf),
    Scratch(ScratchCheckpoint, View),
    Stream(StreamSource, String),
    /// A remote tab: its label and requested URL. The cache comes later.
    Remote(String, String),
}

/// A separately synchronized immutable object that can be installed after admission.
pub(crate) struct ScratchCheckpoint {
    staged: tempfile::NamedTempFile,
    object: Id,
    pub(super) len: u64,
    pub(super) format: crate::document::Format,
    /// CRC-32 of the whole file.
    pub(super) check: u32,
}

/// Cloneable inputs for bulk preparation on a worker outside the registry lock.
#[derive(Clone)]
pub(crate) struct ObjectWriter(Options, Id);

impl ObjectWriter {
    /// Where the object `object` written by instance `creator` is stored.
    pub(crate) fn object_path(&self, creator: Id, object: Id) -> PathBuf {
        self.0.object_path(creator, object)
    }

    pub(crate) fn prepare(
        &self,
        snapshot: Option<&Snapshot>,
        cancel: &Cancellation,
    ) -> io::Result<ScratchCheckpoint> {
        check_cancel(cancel)?;
        let mut staged = tempfile::Builder::new()
            .prefix(&format!("session-object-stage-{:032x}-", self.1.0))
            .tempfile_in(self.0.root.join("objects"))?;
        let (len, format) = snapshot.map_or((0, Default::default()), |snapshot| {
            (snapshot.len(), snapshot.format())
        });
        self.0.reserve(staged.as_file(), len.saturating_add(3))?;
        let mut check = Check::default();
        if let Some(snapshot) = snapshot {
            if format.bom {
                let mark = [0xef, 0xbb, 0xbf];
                staged.write_all(&mark)?;
                check.add(&mark);
            }
            let mut unsynced = Unsynced::default();
            let mut offset = 0;
            while offset < len {
                check_cancel(cancel)?;
                self.0.check(IoPoint::Write)?;
                let window = snapshot
                    .read_window_with_cancel(ByteOffset(offset), 64 << 10, cancel)
                    .map_err(document_error)?;
                let text = window.text().as_bytes();
                staged.write_all(text)?;
                check.add(text);
                offset += text.len() as u64;
                let faults = self.0.faults.as_deref();
                unsynced.wrote(text.len() as u64, staged.as_file(), faults)?;
            }
        }
        self.0.check(IoPoint::Sync)?;
        staged.as_file().sync_all()?;
        Ok(ScratchCheckpoint {
            staged,
            object: Id::fresh()?,
            len,
            format,
            check: check.value(),
        })
    }
}

/// Compare the exact stable row and content authority before changing the catalog.
pub(crate) enum TabChange {
    Add {
        session: Id,
        id: Id,
        kind: NewTab,
    },
    Remove {
        at: TabAuthority,
        content: Option<u64>,
    },
    Reap(TabAuthority, Id),
    Convert {
        at: TabAuthority,
        kind: NewTab,
    },
    Checkpoint {
        at: TabAuthority,
        base: u64,
        object: Option<ScratchCheckpoint>,
        view: View,
    },
    RestoreRetained(TabAuthority),
    /// Take over a remote row whose owner has exited, to restore its cache.
    Adopt(TabAuthority, Id),
    /// Replace an owned remote row's cached body. The row's membership is
    /// unchanged, so the owner's authority stays valid.
    RemoteCache {
        at: TabAuthority,
        object: ScratchCheckpoint,
        details: RemoteDetails,
    },
    /// Keep edits to a file on a server on the row, which has those that this
    /// Instance has `restored` or none. Its membership is unchanged, as the
    /// file is.
    Keep {
        at: TabAuthority,
        edits: Box<KeptCheckpoint>,
        restored: Option<KeptId>,
    },
    /// The kept edits of the row with this identity are saved or discarded.
    EndKept {
        at: TabAuthority,
        ended: KeptId,
    },
}

/// Files to open as tabs of `session`, in this order, each with the ID of its
/// tab.
pub(crate) struct FileBatch {
    pub(crate) session: Id,
    pub(crate) files: Vec<(Id, PathBuf)>,
}

/// What a window leaves behind in a session it stops viewing: the tab it
/// showed and where it stood in the others.
pub(crate) struct ViewBatch {
    pub(crate) session: Id,
    pub(crate) focus: Option<Id>,
    pub(crate) views: Vec<(TabAuthority, SavedView)>,
}

/// A stream row whose owner has exited, and whether it can be restored.
pub(crate) struct DeadStream {
    pub(crate) at: TabAuthority,
    pub(crate) owner: Id,
    /// A remote row with a cached body: adopt it instead of reaping it.
    pub(crate) restorable: bool,
}

impl Registry {
    pub(crate) fn retained(&self, at: TabAuthority) -> io::Result<Tab> {
        let catalog = self.catalog.verify()?;
        let tab = require_tab(catalog.records(), at)?;
        if !matches!(tab.kind, TabKind::Scratch { recovery: true, .. }) {
            return Err(stale_tab());
        }
        Ok(tab.clone())
    }

    /// Look for a dead stream lease independently of the generation counter.
    pub(crate) fn dead_stream(&self, session: Id) -> io::Result<Option<DeadStream>> {
        let catalog = self.catalog.observe()?;
        for tab in catalog.records().tabs() {
            if tab.session == session
                && let TabKind::Stream { owner, remote, .. } = &tab.kind
                && *owner != self.instance
                && !instance_is_live(&self.options.root.join("instances"), *owner)?
            {
                return Ok(Some(DeadStream {
                    at: TabAuthority::from(tab),
                    owner: *owner,
                    restorable: remote.as_ref().is_some_and(|remote| remote.cache.is_some()),
                }));
            }
        }
        Ok(None)
    }

    /// A read lease for initial attachment, explicit switch or background observation.
    pub(crate) fn snapshot(
        &self,
        session: Option<Id>,
        after: Option<u64>,
    ) -> io::Result<Option<CatalogView>> {
        let mut catalog = self.catalog.observe()?;
        let news = after != Some(catalog.generation());
        if news || !catalog.is_confirmed() {
            catalog.confirm(&self.options)?;
        }
        if !news {
            return Ok(None);
        }
        let rows = catalog.records();
        let session = rows
            .sessions()
            .find(|row| session.map_or(row.ordinal == 0, |id| id == row.id))
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Session no longer exists"))?;
        let tabs = rows.tabs();
        let mut tabs: Vec<_> = tabs
            .filter(|tab| tab.session == session.id && !tab.kind.is_retained())
            .cloned()
            .collect();
        let mut groups = session_groups(rows, session.id);
        groups.sort_unstable_by_key(|group| (group.created, group.id));
        let display = DisplayOrder::new(&groups);
        tabs.sort_unstable_by_key(|tab| display.key(tab.placement, tab.order));
        Ok(Some(CatalogView {
            generation: catalog.generation(),
            session,
            groups,
            tabs,
        }))
    }

    /// Distinguish a peer move from a close without loading every session into memory.
    pub(crate) fn relocated(&self, generation: u64, ids: &[Id]) -> io::Result<Vec<Tab>> {
        let catalog = self.catalog.observe()?;
        if catalog.generation() != generation {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Session changed during refresh",
            ));
        }
        Ok(present(catalog.records(), ids))
    }

    /// Report which of `sessions` no longer exist, and the current rows of
    /// `ids` wherever they now are.
    ///
    /// A window uses this for sessions it has parked: another window can
    /// close one without warning it. Session IDs are never reused, so an
    /// absent session stays absent and the answer cannot go stale. A row
    /// that Move All carried out of a closed session is still returned, with
    /// its new session.
    pub(crate) fn departed(&self, sessions: &[Id], ids: &[Id]) -> io::Result<(Vec<Id>, Vec<Tab>)> {
        let catalog = self.catalog.observe()?;
        let rows = catalog.records();
        let absent = sessions.iter().copied();
        let absent = absent.filter(|id| rows.session(*id).is_none()).collect();
        Ok((absent, present(rows, ids)))
    }

    /// The sessions that are on a server, with that.
    pub(crate) fn servers(&self) -> io::Result<Vec<(Id, Server)>> {
        let catalog = self.catalog.observe()?;
        let sessions = catalog.records().sessions();
        let servers = sessions.filter_map(|session| Some((session.id, session.server.clone()?)));
        Ok(servers.collect())
    }

    /// The session `id`.
    pub(crate) fn session(&self, id: Id) -> io::Result<Session> {
        let catalog = self.catalog.observe()?;
        let session = catalog.records().session(id).cloned();
        session.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Session not found"))
    }

    /// How many tabs with kept edits each of these `sessions` has.
    pub(crate) fn kept_in(&self, sessions: &[Id]) -> io::Result<Vec<usize>> {
        let catalog = self.catalog.observe()?;
        let mut counts = vec![0; sessions.len()];
        for tab in catalog.records().tabs() {
            if tab.kind.kept().is_some()
                && let Some(at) = sessions.iter().position(|id| *id == tab.session)
            {
                counts[at] += 1;
            }
        }
        Ok(counts)
    }

    /// Return the session allocated by this generation, even after a later rename.
    pub(crate) fn created_at(&self, generation: u64) -> io::Result<Id> {
        let catalog = self.catalog.observe()?;
        let mut sessions = catalog.records().sessions();
        sessions
            .find(|session| session.created == generation)
            .map(|session| session.id)
            .ok_or_else(|| invalid("Created session no longer exists"))
    }

    pub(crate) fn writer(&self) -> ObjectWriter {
        ObjectWriter(self.options.clone(), self.instance)
    }

    pub(crate) fn instance(&self) -> Id {
        self.instance
    }

    /// Recheck current authority and open the immutable object under the same lock.
    pub(crate) fn pin_scratch(
        &self,
        at: TabAuthority,
        revision: u64,
    ) -> io::Result<(File, PathBuf)> {
        let catalog = self.catalog.verify()?;
        let path = self.scratch_object(catalog.records(), at, revision)?;
        Ok((private_open(&path, false)?, path))
    }

    /// Where the stored texts of several scratches are, each at the content
    /// revision that goes with it, or `None` for one that has changed. The files
    /// are not pinned: a text that is replaced meanwhile is gone.
    pub(crate) fn scratch_objects(
        &self,
        wanted: &[(TabAuthority, u64)],
    ) -> io::Result<Vec<Option<PathBuf>>> {
        let catalog = self.catalog.verify()?;
        let path = |(at, revision): &_| self.scratch_object(catalog.records(), *at, *revision).ok();
        Ok(wanted.iter().map(path).collect())
    }

    fn scratch_object(
        &self,
        records: &Records,
        at: TabAuthority,
        revision: u64,
    ) -> io::Result<PathBuf> {
        let row = require_tab(records, at)?;
        let TabKind::Scratch {
            content,
            creator,
            object,
            ..
        } = row.kind
        else {
            return Err(stale_tab());
        };
        if content != revision {
            return Err(stale_content());
        }
        Ok(self.options.object_path(creator, object))
    }

    /// Page retained overflow from the selected session without loading its objects.
    pub(crate) fn recovery_page(
        &self,
        session: Id,
        cursor: Option<(u64, Id)>,
        previous: bool,
    ) -> io::Result<Vec<Tab>> {
        let catalog = self.catalog.verify()?;
        let key = |row: &Tab| (row.order, row.id);
        let rows = catalog.records().tabs();
        let mut page: Vec<_> = rows
            .filter(|tab| {
                tab.session == session
                    && tab.kind.is_retained()
                    && cursor.is_none_or(|cursor| {
                        if previous {
                            key(tab) < cursor
                        } else {
                            key(tab) > cursor
                        }
                    })
            })
            .collect();
        page.sort_unstable_by_key(|tab| key(tab));
        // Of the ones before the cursor, those next to it.
        let skipped = page.len().saturating_sub(crate::recovery::PAGE_ENTRIES);
        let page = page.into_iter().skip(if previous { skipped } else { 0 });
        Ok(page.take(crate::recovery::PAGE_ENTRIES).cloned().collect())
    }

    /// Save the views of a session's tabs and its focus in one publication, so
    /// leaving a session with many tabs costs one catalog write instead of one per tab.
    ///
    /// The focus and views are hints: a row that has moved, closed or changed
    /// content since the window saw it keeps what the catalog has.
    pub(super) fn prepare_views(rows: &Records, batch: ViewBatch) -> io::Result<Update> {
        let mut session = require_session(rows, batch.session)?;
        session.focus = None;
        let mut views: HashMap<_, _> = batch
            .views
            .into_iter()
            .map(|(at, view)| (at.id, (at, view)))
            .collect();
        let mut tabs = Vec::with_capacity(views.len());
        for tab in rows.tabs() {
            if batch.focus == Some(tab.id) && tab.session == session.id {
                session.focus = batch.focus;
            }
            let Some((at, view)) = views.remove(&tab.id) else {
                continue;
            };
            let current = match (&tab.kind, view.binding) {
                (TabKind::Scratch { content, .. }, Binding::Scratch(expected)) => {
                    *content == expected
                }
                (TabKind::Named { .. }, Binding::Named(_)) => true,
                _ => false,
            };
            if current && TabAuthority::from(tab) == at {
                tabs.push(TabUpdate {
                    replaces: Some(tab.id),
                    replacement: Some(Tab {
                        view: Some(view),
                        ..tab.clone()
                    }),
                });
            }
        }
        Ok(Update {
            sessions: vec![session],
            tabs,
            ..Update::default()
        })
    }

    /// Add a tab for each file, or leave a file out for the reasons for which
    /// [`TabChange::Add`] fails. It does not keep the others out.
    pub(super) fn prepare_files(
        &self,
        rows: &Records,
        generation: u64,
        batch: FileBatch,
    ) -> io::Result<Update> {
        let mut session = require_session(rows, batch.session)?;
        let peers = self.peers(rows)?;
        let mut open: HashSet<OsString> = rows
            .tabs()
            .filter(|tab| tab.session == session.id)
            .filter_map(|tab| match &tab.kind {
                TabKind::Named { path, .. } => Some(path.clone().into_os_string()),
                _ => None,
            })
            .collect();
        let mut order = next_order(rows, session.id)?;
        let mut update = Update::default();
        for (id, path) in batch.files {
            let tab = Tab {
                id,
                session: session.id,
                order,
                membership: generation,
                placement: Placement::Ungrouped,
                kind: TabKind::named(path.clone()),
                view: None,
            };
            let fits = || {
                if rows.is_taken(id) {
                    return Err(taken());
                }
                peers.check_path(session.server.as_ref(), &path)?;
                if open.contains(path.as_os_str()) {
                    return Err(duplicate());
                }
                codec::write_record(&mut io::sink(), Record::Tab(tab.clone()))
            };
            if let Err(error) = fits() {
                update.refused_files.push((id, error));
                continue;
            }
            open.insert(path.into_os_string());
            order = order_after(order)?;
            update.tabs.push(TabUpdate {
                replaces: None,
                replacement: Some(tab),
            });
        }
        if !update.tabs.is_empty() {
            session.membership = generation;
            update.sessions.push(session);
        }
        Ok(update)
    }

    pub(super) fn prepare_tab(
        &self,
        rows: &Records,
        generation: u64,
        change: TabChange,
    ) -> io::Result<Update> {
        let (session, tab) = match change {
            TabChange::Add { session, id, kind } => {
                let mut session = require_session(rows, session)?;
                if let NewTab::Named(destination) = &kind {
                    self.peers(rows)?
                        .check_path(session.server.as_ref(), destination)?;
                }
                let order = new_order(rows, session.id, id, &kind)?;
                let (kind, view) = self.install_kind(kind, generation)?;
                let tab = Tab {
                    id,
                    session: session.id,
                    order,
                    membership: generation,
                    placement: Placement::Ungrouped,
                    kind,
                    view,
                };
                session.membership = generation;
                (
                    Some(session),
                    Some(TabUpdate {
                        replaces: None,
                        replacement: Some(tab),
                    }),
                )
            }
            TabChange::Remove { at, .. } | TabChange::Reap(at, _) => {
                let old = require_tab(rows, at)?;
                if let TabChange::Remove { content, .. } = change
                    && content
                        != match &old.kind {
                            TabKind::Scratch { content, .. } => Some(*content),
                            _ => None,
                        }
                {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "Scratch changed after Close was requested. The published scratch was kept.",
                    ));
                }
                if let TabChange::Reap(_, owner) = change
                    && (!matches!(old.kind, TabKind::Stream { owner: actual, .. } if owner == actual)
                        || instance_is_live(&self.options.root.join("instances"), owner)?)
                {
                    return Err(stale_tab());
                }
                // What a stream has read is only in the window that reads it.
                if let TabKind::Stream { owner, label, .. } = &old.kind
                    && *owner != self.instance
                    && matches!(change, TabChange::Remove { .. })
                    && instance_is_live(&self.options.root.join("instances"), *owner)?
                {
                    return Err(KeptElsewhere::error(read_elsewhere(label)));
                }
                self.peers(rows)?.check_work(at.id, true)?;
                let mut session = require_session(rows, at.session)?;
                session.focus = session.focus.filter(|id| *id != at.id);
                session.membership = generation;
                (
                    Some(session),
                    Some(TabUpdate {
                        replaces: Some(at.id),
                        replacement: None,
                    }),
                )
            }
            TabChange::Convert { at, kind } => {
                let mut tab = require_tab(rows, at)?.clone();
                let peers = self.peers(rows)?;
                peers.check_work(at.id, true)?;
                if let NewTab::Named(destination) = &kind {
                    peers.check_path(rows.server(at.session), destination)?;
                    check_path_duplicate(rows, at.session, at.id, destination)?;
                }
                let (mut kind, view) = self.install_kind(kind, generation)?;
                // Kept edits end when the window that has them says so. This
                // one can be another, which has saved its own text.
                if let (TabKind::Named { kept, .. }, Some(old)) = (&mut kind, tab.kind.kept()) {
                    let mut old = Box::new(old.clone());
                    old.noted.moved = true;
                    *kept = Some(old);
                }
                tab.membership = generation;
                tab.kind = kind;
                tab.view = view;
                (
                    None,
                    Some(TabUpdate {
                        replaces: Some(at.id),
                        replacement: Some(tab),
                    }),
                )
            }
            TabChange::Checkpoint {
                at,
                base,
                object,
                view,
            } => {
                let mut tab = require_tab(rows, at)?.clone();
                self.peers(rows)?.check_work(at.id, false)?;
                let TabKind::Scratch { content, .. } = tab.kind else {
                    return Err(stale_tab());
                };
                if content != base {
                    return Err(stale_content());
                }
                tab.view = if let Some(object) = object {
                    let (kind, view) =
                        self.install_kind(NewTab::Scratch(object, view), generation)?;
                    tab.kind = kind;
                    view
                } else {
                    Some(SavedView {
                        binding: Binding::Scratch(content),
                        view,
                    })
                };
                (
                    None,
                    Some(TabUpdate {
                        replaces: Some(at.id),
                        replacement: Some(tab),
                    }),
                )
            }
            TabChange::Adopt(at, owner) => {
                let mut tab = require_tab(rows, at)?.clone();
                let TabKind::Stream {
                    owner: actual,
                    remote: Some(remote),
                    ..
                } = &mut tab.kind
                else {
                    return Err(stale_tab());
                };
                if *actual != owner
                    || remote.cache.is_none()
                    || instance_is_live(&self.options.root.join("instances"), owner)?
                {
                    return Err(stale_tab());
                }
                *actual = self.instance;
                // Peers see a new membership and drop their "another window" view.
                tab.membership = generation;
                let mut session = require_session(rows, at.session)?;
                session.membership = generation;
                (
                    Some(session),
                    Some(TabUpdate {
                        replaces: Some(at.id),
                        replacement: Some(tab),
                    }),
                )
            }
            TabChange::RemoteCache {
                at,
                object,
                details,
            } => {
                let mut tab = require_tab(rows, at)?.clone();
                let TabKind::Stream {
                    owner,
                    remote: Some(remote),
                    ..
                } = &mut tab.kind
                else {
                    return Err(stale_tab());
                };
                if *owner != self.instance || object.len > REMOTE_CACHE_LIMIT {
                    return Err(stale_tab());
                }
                let len = object.len;
                let object = self.persist(object)?;
                self.sync_objects()?;
                remote.cache = Some(RemoteCache {
                    creator: self.instance,
                    object,
                    len,
                    details,
                });
                (
                    None,
                    Some(TabUpdate {
                        replaces: Some(at.id),
                        replacement: Some(tab),
                    }),
                )
            }
            TabChange::Keep {
                at,
                edits,
                restored,
            } => {
                let tab = self.with_kept(rows, at, *edits, restored)?;
                (
                    None,
                    Some(TabUpdate {
                        replaces: Some(at.id),
                        replacement: Some(tab),
                    }),
                )
            }
            TabChange::EndKept { at, ended } => {
                let tab = Self::without_kept(rows, at, ended)?;
                (
                    None,
                    Some(TabUpdate {
                        replaces: Some(at.id),
                        replacement: Some(tab),
                    }),
                )
            }
            TabChange::RestoreRetained(at) => {
                let mut tab = require_tab(rows, at)?.clone();
                self.peers(rows)?.check_work(at.id, true)?;
                let TabKind::Scratch { recovery, .. } = &mut tab.kind else {
                    return Err(stale_tab());
                };
                if !*recovery {
                    return Err(stale_tab());
                }
                *recovery = false;
                // It arrives as the last tab, not where it stood before the
                // upgrade that retained it.
                tab.order = next_order(rows, at.session)?;
                tab.membership = generation;
                let mut session = require_session(rows, at.session)?;
                session.membership = generation;
                (
                    Some(session),
                    Some(TabUpdate {
                        replaces: Some(at.id),
                        replacement: Some(tab),
                    }),
                )
            }
        };
        Ok(Update {
            sessions: session.into_iter().collect(),
            tabs: tab.into_iter().collect(),
            ..Update::default()
        })
    }

    /// Give a prepared text its name in the recovery store.
    pub(super) fn persist(&self, checkpoint: ScratchCheckpoint) -> io::Result<Id> {
        let ScratchCheckpoint { staged, object, .. } = checkpoint;
        staged
            .persist_noclobber(self.options.object_path(self.instance, object))
            .map_err(|error| error.error)?;
        Ok(object)
    }

    /// Make sure that the names in the recovery store survive a crash.
    pub(super) fn sync_objects(&self) -> io::Result<()> {
        File::open(self.options.root.join("objects"))?.sync_all()
    }

    pub(super) fn install_kind(
        &self,
        kind: NewTab,
        generation: u64,
    ) -> io::Result<(TabKind, Option<SavedView>)> {
        Ok(match kind {
            NewTab::Named(path) => (TabKind::named(path), None),
            NewTab::Stream(source, label) => (
                TabKind::Stream {
                    owner: self.instance,
                    source,
                    label,
                    remote: None,
                },
                None,
            ),
            NewTab::Remote(label, url) => (
                TabKind::Stream {
                    owner: self.instance,
                    source: StreamSource::Remote,
                    label,
                    remote: Some(Box::new(RemoteRow { url, cache: None })),
                },
                None,
            ),
            NewTab::Scratch(checkpoint, view) => {
                let (len, format) = (checkpoint.len, checkpoint.format);
                let object = self.persist(checkpoint)?;
                self.sync_objects()?;
                (
                    TabKind::Scratch {
                        content: generation,
                        creator: self.instance,
                        object,
                        len,
                        format,
                        recovery: false,
                        diagnostic: String::new(),
                    },
                    Some(SavedView {
                        binding: Binding::Scratch(generation),
                        view,
                    }),
                )
            }
        })
    }
}

pub(super) fn require_session(rows: &Records, id: Id) -> io::Result<Session> {
    rows.session(id)
        .cloned()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Session no longer exists"))
}

pub(super) fn require_tab(rows: &Records, at: TabAuthority) -> io::Result<&Tab> {
    rows.tab(at.id)
        .filter(|tab| TabAuthority::from(*tab) == at)
        .ok_or_else(stale_tab)
}

/// The rows of those of `ids` that the catalog has, in its order.
fn present(rows: &Records, ids: &[Id]) -> Vec<Tab> {
    let ids: HashSet<_> = ids.iter().collect();
    let tabs = rows.tabs().filter(|tab| ids.contains(&tab.id));
    tabs.cloned().collect()
}

fn new_order(rows: &Records, session: Id, id: Id, kind: &NewTab) -> io::Result<u64> {
    if rows.is_taken(id) {
        return Err(taken());
    }
    let order = next_order(rows, session)?;
    if let NewTab::Named(destination) = kind {
        check_path_duplicate(rows, session, id, destination)?;
    }
    Ok(order)
}

fn taken() -> io::Error {
    invalid("Tab identity already exists")
}

fn duplicate() -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        "This path already has a tab in the session",
    )
}

/// The order value after `order`.
pub(super) fn order_after(order: u64) -> io::Result<u64> {
    order
        .checked_add(1)
        .ok_or_else(|| invalid("Tab ordering limit reached"))
}

/// The first order value above every row of the session, retained scratches
/// included.
fn next_order(rows: &Records, session: Id) -> io::Result<u64> {
    let tabs = rows.tabs().filter(|tab| tab.session == session);
    let last = tabs.map(|tab| tab.order).max();
    last.map_or(Ok(0), order_after)
}

pub(super) fn check_path_duplicate(
    rows: &Records,
    session: Id,
    id: Id,
    destination: &Path,
) -> io::Result<()> {
    let mut tabs = rows
        .tabs()
        .filter(|tab| tab.session == session && tab.id != id);
    if tabs.any(|tab| matches!(&tab.kind, TabKind::Named { path, .. } if path.as_os_str() == destination.as_os_str()))
    {
        return Err(duplicate());
    }
    Ok(())
}

pub(super) fn stale_tab() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        "Tab membership changed in another window",
    )
}

fn stale_content() -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        "Scratch changed in another window. Your edits are still in this tab.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recovery::{
        catalog::{
            NamedVersion,
            registry::{
                Change, PlaceBatch, PlaceTab, PlaceTo,
                closing::tests::{create, named, options, retain, scratch},
                placement::tests::Fixture,
            },
        },
        profile::{transact, transact_files, transact_tab},
    };
    #[cfg(target_os = "linux")]
    use crate::{
        document::{Document, FaultInjector},
        test_support::unsynced,
    };
    #[cfg(target_os = "linux")]
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };

    /// Looks before each write how much of the object that is being written waits
    /// for the disk, and counts the syncs. Fails the sync it is told to.
    #[cfg(target_os = "linux")]
    #[derive(Debug, Default)]
    struct Watched {
        objects: PathBuf,
        most: AtomicU64,
        syncs: AtomicU64,
        fails: AtomicU64,
    }

    #[cfg(target_os = "linux")]
    impl Watched {
        fn look(&self) -> u64 {
            let staged = std::fs::read_dir(&self.objects).into_iter().flatten();
            let waits = staged
                .flatten()
                .filter_map(|file| unsynced(&File::open(file.path()).ok()?))
                .sum();
            self.most.fetch_max(waits, Ordering::AcqRel);
            waits
        }
    }

    #[cfg(target_os = "linux")]
    impl FaultInjector for Watched {
        fn check(&self, point: IoPoint) -> io::Result<()> {
            self.look();
            if point == IoPoint::Sync
                && self.syncs.fetch_add(1, Ordering::AcqRel) + 1
                    == self.fails.load(Ordering::Acquire)
            {
                return Err(io::Error::from_raw_os_error(nix::libc::EIO));
            }
            Ok(())
        }
    }

    /// Linux counts what waits for the disk as memory of ede, and kills it when
    /// a limit is reached before the disk has taken enough. The copy of an
    /// unnamed tab for the next start can have any size.
    #[cfg(target_os = "linux")]
    #[test]
    fn little_of_a_copy_waits_for_the_disk() {
        let fixture = tempfile::tempdir().unwrap();
        let mut options = options(fixture.path());
        let disk = Arc::new(Watched {
            objects: options.root.join("objects"),
            ..Watched::default()
        });
        options.faults = Some(disk.clone());
        let registry = Registry::open(options).unwrap();
        let text = "line of 16 bytes".repeat(30 << 16);
        let path = fixture.path().join("large");
        std::fs::write(&path, &text).unwrap();
        let cancel = Cancellation::default();
        let document = Document::open(&path, Default::default(), &cancel, |_| {}).unwrap();
        let snapshot = document.snapshot().unwrap();
        disk.syncs.store(0, Ordering::Release);
        let object = registry.writer().prepare(Some(&snapshot), &cancel).unwrap();
        // 30 MiB: three times on the way, and at the end.
        assert_eq!(disk.syncs.load(Ordering::Acquire), 4);
        let most = disk.most.load(Ordering::Acquire);
        // One piece more, because it is written before it is counted.
        assert!(most <= (8 << 20) + (64 << 10), "{most} bytes wait");
        assert_eq!(std::fs::read_to_string(object.staged.path()).unwrap(), text);

        // What the disk did not take reads as zeros later, so nothing is stored.
        disk.syncs.store(0, Ordering::Release);
        disk.fails.store(2, Ordering::Release);
        let failed = registry.writer().prepare(Some(&snapshot), &cancel);
        assert_eq!(failed.err().unwrap().raw_os_error(), Some(nix::libc::EIO));
    }

    /// TEMPORARY, for the measurement on GitHub.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "measurement"]
    fn measure_large_copies() {
        let fixture = tempfile::tempdir().unwrap();
        let mut options = options(fixture.path());
        let watch = std::env::var_os("EDE_WATCH").is_some();
        let disk = Arc::new(Watched {
            objects: options.root.join("objects"),
            ..Watched::default()
        });
        if watch {
            options.faults = Some(disk.clone());
        }
        let registry = Registry::open(options).unwrap();
        let path = fixture.path().join("large");
        let mib: usize = std::env::var("EDE_MIB").unwrap().parse().unwrap();
        let mut file = File::create(&path).unwrap();
        let piece = "line of 16 bytes".repeat(1 << 16);
        for index in 0..mib {
            file.write_all(piece.as_bytes()).unwrap();
            if index % 8 == 7 {
                file.sync_data().unwrap();
            }
        }
        file.sync_all().unwrap();
        let cancel = Cancellation::default();
        let document = Document::open(&path, Default::default(), &cancel, |_| {}).unwrap();
        let snapshot = document.snapshot().unwrap();
        for copy in 0..5 {
            eprintln!("copy {copy} begins");
            let started = std::time::Instant::now();
            drop(registry.writer().prepare(Some(&snapshot), &cancel).unwrap());
            eprintln!(
                "copy {copy} done in {:.2} s, most waiting {} MB",
                started.elapsed().as_secs_f64(),
                disk.most.load(Ordering::Acquire) >> 20
            );
        }
    }

    /// What a stream has read is only in the window that reads it, so only that
    /// window can remove its row, until it is gone.
    #[test]
    fn a_stream_row_is_removed_by_its_window() {
        let fixture = tempfile::tempdir().unwrap();
        let mut owner = Registry::open(options(fixture.path())).unwrap();
        let mut peer = Registry::open(options(fixture.path())).unwrap();
        let session = create(&mut owner, "Work").id;
        let stream = |owner: &mut Registry| {
            let add = TabChange::Add {
                session,
                id: Id::fresh().unwrap(),
                kind: NewTab::Stream(StreamSource::Stdin, "Stdin".into()),
            };
            let at = TabAuthority::from(&transact_tab(owner, add).unwrap());
            move || Change::Tab(TabChange::Remove { at, content: None })
        };
        let (first, second) = (stream(&mut owner), stream(&mut owner));
        let refused = transact(&mut peer, first()).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(
            refused.to_string(),
            "Another window has the text of Stdin. Close it in that window."
        );
        transact(&mut owner, first()).unwrap();
        drop(owner);
        transact(&mut peer, second()).unwrap();
        let view = peer.snapshot(Some(session), None).unwrap().unwrap();
        assert!(view.tabs.is_empty());
    }

    /// Leaving a session saves the views of rows that are still as the window
    /// saw them. A row that moved, closed or changed content keeps what the
    /// catalog has, and a focus outside the session is dropped.
    #[test]
    fn leaving_saves_views_only_on_unchanged_rows() {
        let fixture = tempfile::tempdir().unwrap();
        let mut owner = Registry::open(options(fixture.path())).unwrap();
        let session = create(&mut owner, "Left").id;
        let elsewhere = create(&mut owner, "Other").id;
        let file = named(&mut owner, session, &fixture.path().join("file"));
        let same = scratch(&mut owner, session, "same");
        let edited = scratch(&mut owner, session, "edited");
        let moved = scratch(&mut owner, session, "moved");
        let closed = named(&mut owner, session, &fixture.path().join("closed"));
        let other = named(&mut owner, elsewhere, &fixture.path().join("other"));
        transact(
            &mut owner,
            Change::Tab(TabChange::Remove {
                at: TabAuthority::from(&closed),
                content: None,
            }),
        )
        .unwrap();
        let view = View {
            caret: 3,
            ..View::default()
        };
        let version = NamedVersion {
            device: 1,
            inode: 2,
            len: 3,
            modified: (4, 5),
            changed: (6, 7),
        };
        let saved = |tab: &Tab, stale: u64| {
            let binding = match tab.kind {
                TabKind::Scratch { content, .. } => Binding::Scratch(content + stale),
                _ => Binding::Named(version),
            };
            (TabAuthority::from(tab), SavedView { binding, view })
        };
        let mut left = saved(&moved, 0);
        left.0.membership += 1;
        let batch = |focus| ViewBatch {
            session,
            focus,
            views: vec![
                saved(&file, 0),
                saved(&same, 0),
                saved(&edited, 1),
                left,
                saved(&closed, 0),
            ],
        };
        for (focus, kept) in [(same.id, Some(same.id)), (other.id, None)] {
            transact(&mut owner, Change::Views(batch(Some(focus)))).unwrap();
            let after = owner.snapshot(Some(session), None).unwrap().unwrap();
            assert_eq!(after.session.focus, kept);
            let views: Vec<_> = after.tabs.iter().map(|tab| (tab.id, tab.view)).collect();
            assert_eq!(
                views,
                [
                    (file.id, Some(saved(&file, 0).1)),
                    (same.id, Some(saved(&same, 0).1)),
                    (edited.id, edited.view),
                    (moved.id, moved.view),
                ]
            );
        }
        let mut gone = batch(None);
        gone.session = Id::fresh().unwrap();
        let error = transact(&mut owner, Change::Views(gone)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
    /// C8: a transaction that changes what a tab holds, who owns it or where
    /// its cursor is leaves it where it is.
    #[test]
    fn content_owner_and_view_changes_keep_the_placement() {
        let mut work = Fixture::new("ab");
        let session = work.session;
        let text = scratch(&mut work.registry, session, "text");
        let mut peer = Registry::open(work.options.clone()).unwrap();
        let page = transact_tab(
            &mut peer,
            TabChange::Add {
                session,
                id: Id::fresh().unwrap(),
                kind: NewTab::Remote("page".into(), "https://example.com/".into()),
            },
        )
        .unwrap();
        for row in [&text, &page] {
            let place = PlaceBatch {
                session,
                tabs: vec![PlaceTab {
                    at: TabAuthority::from(row),
                    from: Placement::Ungrouped,
                    name: String::new(),
                }],
                to: PlaceTo::Pinned,
            };
            work.change(Change::Place(place)).unwrap();
        }
        work.grouped("b", "Docs");
        let row = |registry: &Registry, id: Id| registry.saved().tab(id).unwrap().clone();
        // Runs a change on the row and returns it, still where it was.
        let kept = |registry: &mut Registry, id: Id, change: Change| {
            let before = row(registry, id);
            transact(registry, change).unwrap();
            let after = row(registry, id);
            assert_ne!(after.placement, Placement::Ungrouped);
            assert_eq!(after.placement, before.placement);
            assert_eq!(after.order, before.order);
            assert_ne!(after, before, "the change did something");
            after
        };
        let object = |registry: &Registry| {
            let writer = registry.writer();
            writer.prepare(None, &Cancellation::default()).unwrap()
        };
        let view = View {
            caret: 1,
            ..View::default()
        };

        let TabKind::Scratch { content, .. } = text.kind else {
            panic!("a scratch")
        };
        let checkpoint = |object, base, view| {
            Change::Tab(TabChange::Checkpoint {
                at: TabAuthority::from(&text),
                base,
                object,
                view,
            })
        };
        let registry = &mut work.registry;
        kept(registry, text.id, checkpoint(None, content, view));
        let new = Some(object(registry));
        let text = kept(registry, text.id, checkpoint(new, content, view));
        let views = ViewBatch {
            session,
            focus: Some(text.id),
            views: vec![(
                TabAuthority::from(&text),
                SavedView {
                    view: View::default(),
                    ..text.view.unwrap()
                },
            )],
        };
        let text = kept(registry, text.id, Change::Views(views));
        // Save As turns the scratch into a named tab.
        let convert = Change::Tab(TabChange::Convert {
            at: TabAuthority::from(&text),
            kind: NewTab::Named("/saved".into()),
        });
        kept(registry, text.id, convert);

        let cache = Change::Tab(TabChange::RemoteCache {
            at: TabAuthority::from(&page),
            object: object(&peer),
            details: RemoteDetails {
                saved: 1,
                final_url: "https://example.com/".into(),
                content_type: None,
                etag: None,
                last_modified: None,
            },
        });
        let page = kept(&mut peer, page.id, cache);
        let owner = peer.instance();
        drop(peer);
        let adopt = TabChange::Adopt(TabAuthority::from(&page), owner);
        kept(&mut work.registry, page.id, Change::Tab(adopt));

        let grouped = work.row("b").id;
        let retarget = Change::RetargetPaths {
            spellings: vec![("/b".into(), "/c".into())],
            server: None,
        };
        kept(&mut work.registry, grouped, retarget);
        assert_eq!(work.shown(), "*saved *page Docs:c a");
    }

    /// C8: a scratch restored from Recovery is the last tab, whatever order
    /// it had when it was retained, and it is ungrouped.
    #[test]
    fn a_restored_scratch_arrives_last() {
        let mut work = Fixture::new("");
        let session = work.session;
        let first = scratch(&mut work.registry, session, "retained");
        for name in ["/a", "/b"] {
            named(&mut work.registry, session, Path::new(name));
        }
        retain(&work.options, first.id, "missing");
        work.grouped("b", "Docs");
        let highest = work.row("b").order;
        let restore = TabChange::RestoreRetained(TabAuthority::from(&first));
        let restored = transact_tab(&mut work.registry, restore).unwrap();
        assert_eq!(restored.order, highest + 1);
        assert_eq!(work.shown(), "Docs:b a scratch");
    }

    /// Stage 04, C1: files are added together, in their order and in one
    /// change. One that cannot have a tab does not keep the others out.
    #[test]
    fn several_files_are_added_in_one_change() {
        let mut work = Fixture::new("a");
        let session = work.session;
        let mut peer = Registry::open(work.options.clone()).unwrap();
        let of_peer = scratch(&mut peer, session, "of the peer");
        peer.reserve_save_as(
            TabAuthority::from(&of_peer),
            work_content(&of_peer),
            Id::fresh().unwrap(),
            "/reserved".into(),
        )
        .unwrap();
        let before = work
            .registry
            .snapshot(Some(session), None)
            .unwrap()
            .unwrap();

        let long = format!("/{}", "x".repeat(64 << 10));
        let names = ["/b", "/a", "/c", "/reserved", "/b", &long, "/d"];
        let files: Vec<_> = names
            .iter()
            .map(|name| (Id::fresh().unwrap(), PathBuf::from(name)))
            .collect();
        let batch = FileBatch {
            session,
            files: files.clone(),
        };
        let (opened, unconfirmed) = transact_files(&mut work.registry, batch).unwrap();
        assert!(unconfirmed.is_none());
        let id = |n: usize| files[n].0;
        let added: Vec<_> = opened.tabs.iter().map(|tab| tab.id).collect();
        assert_eq!(added, [id(0), id(2), id(6)]);
        let refused: Vec<_> = opened.refused.iter().map(|(id, _)| *id).collect();
        assert_eq!(refused, [id(1), id(3), id(4), id(5)]);
        let reason = |n: usize| opened.refused[n].1.to_string();
        assert_eq!(reason(0), "This path already has a tab in the session");
        assert_eq!(reason(1), "Another window reserved this Save As path");
        assert_eq!(reason(2), reason(0));

        let after = work
            .registry
            .snapshot(Some(session), None)
            .unwrap()
            .unwrap();
        assert_eq!(after.generation, before.generation + 1);
        assert_eq!(work.shown(), "a scratch b c d");
    }

    fn work_content(tab: &Tab) -> Option<u64> {
        match tab.kind {
            TabKind::Scratch { content, .. } => Some(content),
            _ => None,
        }
    }
}
