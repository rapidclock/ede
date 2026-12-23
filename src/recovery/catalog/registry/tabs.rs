//! Membership and content transactions for active profile sessions.

use super::{
    Group, Placement, Reader, Record, Registry, Session, SessionUpdate, Tab, TabUpdate, Update,
    instance_is_live, invalid,
};
use crate::{
    document::{ByteOffset, Cancellation, IoPoint, Snapshot},
    recovery::{
        Id, Options, View,
        catalog::{
            Binding, REMOTE_CACHE_LIMIT, RemoteCache, RemoteDetails, RemoteRow, SavedView,
            StreamSource, TabKind, groups::DisplayOrder,
        },
        check_cancel, document_error, lock_file, private_open,
    },
};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
};

/// Tab identity and the specific membership revision admitted by the editor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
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
    len: u64,
    format: crate::document::Format,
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
        if let Some(snapshot) = snapshot {
            if format.bom {
                staged.write_all(&[0xef, 0xbb, 0xbf])?;
            }
            let mut offset = 0;
            while offset < len {
                check_cancel(cancel)?;
                self.0.check(IoPoint::Write)?;
                let window = snapshot
                    .read_window_with_cancel(ByteOffset(offset), 64 << 10, cancel)
                    .map_err(document_error)?;
                staged.write_all(window.text().as_bytes())?;
                offset += window.text().len() as u64;
            }
        }
        self.0.check(IoPoint::Sync)?;
        staged.as_file().sync_all()?;
        Ok(ScratchCheckpoint {
            staged,
            object: Id::fresh()?,
            len,
            format,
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
        let _guard = lock_file(&self.lock, &Cancellation::default())?;
        let path = self.path();
        self.verify(&path)?;
        let tab = require_tab(&path, at)?;
        if !matches!(tab.kind, TabKind::Scratch { recovery: true, .. }) {
            return Err(stale_tab());
        }
        Ok(tab)
    }
    /// Look for a dead stream lease independently of the generation counter.
    pub(crate) fn dead_stream(&self, session: Id) -> io::Result<Option<DeadStream>> {
        let _guard = lock_file(&self.lock, &Cancellation::default())?;
        for row in Reader::open(&self.path())? {
            if let Record::Tab(tab) = row?
                && tab.session == session
                && let TabKind::Stream { owner, remote, .. } = &tab.kind
                && *owner != self.instance
                && !instance_is_live(&self.options.root.join("instances"), *owner)?
            {
                return Ok(Some(DeadStream {
                    at: TabAuthority::from(&tab),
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
        let _guard = lock_file(&self.lock, &Cancellation::default())?;
        let path = self.path();
        if after == Some(Reader::open(&path)?.generation) {
            return Ok(None);
        }
        let generation = self.verify(&path)?;
        let mut selected = None;
        let mut tabs = Vec::with_capacity(crate::TAB_LIMIT);
        let mut groups = Vec::new();
        for row in Reader::open(&path)? {
            match row? {
                Record::Session(row) if session.map_or(row.ordinal == 0, |id| id == row.id) => {
                    selected = Some(row)
                }
                Record::Tab(row)
                    if selected
                        .as_ref()
                        .is_some_and(|session| session.id == row.session)
                        && !row.kind.is_retained() =>
                {
                    tabs.push(row)
                }
                Record::Group(row)
                    if selected
                        .as_ref()
                        .is_some_and(|session| session.id == row.session) =>
                {
                    groups.push(row)
                }
                _ => {}
            }
        }
        let session = selected
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Session no longer exists"))?;
        groups.sort_unstable_by_key(|group| (group.created, group.id));
        let display = DisplayOrder::new(&groups);
        tabs.sort_unstable_by_key(|tab| display.key(tab.placement, tab.order));
        Ok(Some(CatalogView {
            generation,
            session,
            groups,
            tabs,
        }))
    }

    /// Distinguish a peer move from a close without loading every session into memory.
    pub(crate) fn relocated(&self, generation: u64, ids: &[Id]) -> io::Result<Vec<Tab>> {
        let _guard = lock_file(&self.lock, &Cancellation::default())?;
        let path = self.path();
        if Reader::open(&path)?.generation != generation {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Session changed during refresh",
            ));
        }
        let mut rows = Vec::new();
        for row in Reader::open(&path)? {
            if let Record::Tab(tab) = row?
                && ids.contains(&tab.id)
            {
                rows.push(tab);
            }
        }
        Ok(rows)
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
        let _guard = lock_file(&self.lock, &Cancellation::default())?;
        let mut absent = sessions.to_vec();
        let mut rows = Vec::new();
        for row in Reader::open(&self.path())? {
            match row? {
                Record::Session(session) => absent.retain(|id| *id != session.id),
                Record::Tab(tab) if ids.contains(&tab.id) => rows.push(tab),
                _ => {}
            }
        }
        Ok((absent, rows))
    }

    /// Return the session allocated by this generation, even after a later rename.
    pub(crate) fn created_at(&self, generation: u64) -> io::Result<Id> {
        let _guard = lock_file(&self.lock, &Cancellation::default())?;
        for row in Reader::open(&self.path())? {
            if let Record::Session(session) = row?
                && session.created == generation
            {
                return Ok(session.id);
            }
        }
        Err(invalid("Created session no longer exists"))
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
        let _guard = lock_file(&self.lock, &Cancellation::default())?;
        let path = self.path();
        self.verify(&path)?;
        let row = require_tab(&path, at)?;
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
        let path = self.options.object_path(creator, object);
        Ok((private_open(&path, false)?, path))
    }

    /// Page retained overflow from the selected session without loading its objects.
    pub(crate) fn recovery_page(
        &self,
        session: Id,
        cursor: Option<(u64, Id)>,
        previous: bool,
    ) -> io::Result<Vec<Tab>> {
        let _guard = lock_file(&self.lock, &Cancellation::default())?;
        let path = self.path();
        self.verify(&path)?;
        let mut page = Vec::with_capacity(crate::recovery::PAGE_ENTRIES);
        let key = |row: &Tab| (row.order, row.id);
        for row in Reader::open(&path)? {
            let Record::Tab(tab) = row? else { continue };
            if tab.session != session
                || !matches!(tab.kind, TabKind::Scratch { recovery: true, .. })
                || cursor.is_some_and(|cursor| {
                    if previous {
                        key(&tab) >= cursor
                    } else {
                        key(&tab) <= cursor
                    }
                })
            {
                continue;
            }
            let index = page.partition_point(|row| {
                if previous {
                    key(row) > key(&tab)
                } else {
                    key(row) < key(&tab)
                }
            });
            if index < crate::recovery::PAGE_ENTRIES {
                if page.len() == crate::recovery::PAGE_ENTRIES {
                    page.pop();
                }
                page.insert(index, tab);
            }
        }
        if previous {
            page.reverse();
        }
        Ok(page)
    }

    /// Save the views of a session's tabs and its focus in one publication, so
    /// leaving a full session costs one catalog write instead of one per tab.
    ///
    /// The focus and views are hints: a row that has moved, closed or changed
    /// content since the window saw it keeps what the catalog has.
    pub(super) fn prepare_views(path: &Path, batch: ViewBatch) -> io::Result<Update> {
        let mut session = require_session(path, batch.session)?;
        session.focus = None;
        let mut views: HashMap<_, _> = batch
            .views
            .into_iter()
            .map(|(at, view)| (at.id, (at, view)))
            .collect();
        let mut tabs = Vec::with_capacity(views.len());
        for row in Reader::open(path)? {
            let Record::Tab(mut tab) = row? else { continue };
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
            if current && TabAuthority::from(&tab) == at {
                tab.view = Some(view);
                tabs.push(TabUpdate {
                    replaces: Some(tab.id),
                    replacement: Some(tab),
                });
            }
        }
        Ok(Update {
            sessions: vec![SessionUpdate {
                replaces: Some(session.id),
                session,
            }],
            tabs,
            ..Update::default()
        })
    }

    pub(super) fn prepare_tab(
        &self,
        path: &Path,
        generation: u64,
        change: TabChange,
    ) -> io::Result<Update> {
        let (session, tab) = match change {
            TabChange::Add { session, id, kind } => {
                let mut session = require_session(path, session)?;
                if let NewTab::Named(destination) = &kind {
                    self.check_peer_path(destination)?;
                }
                let order = new_order(path, session.id, id, &kind)?;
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
                let old = require_tab(path, at)?;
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
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        super::closing::captured_elsewhere(label),
                    ));
                }
                self.check_peer_work(at.id, true)?;
                let mut session = require_session(path, at.session)?;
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
                let mut tab = require_tab(path, at)?;
                self.check_peer_work(at.id, true)?;
                if let NewTab::Named(destination) = &kind {
                    self.check_peer_path(destination)?;
                    check_path_duplicate(path, at.session, at.id, destination)?;
                }
                let (kind, view) = self.install_kind(kind, generation)?;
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
                let mut tab = require_tab(path, at)?;
                self.check_peer_work(at.id, false)?;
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
                let mut tab = require_tab(path, at)?;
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
                let mut session = require_session(path, at.session)?;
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
                let mut tab = require_tab(path, at)?;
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
                let ScratchCheckpoint {
                    staged,
                    object,
                    len,
                    ..
                } = object;
                staged
                    .persist_noclobber(self.options.object_path(self.instance, object))
                    .map_err(|error| error.error)?;
                File::open(self.options.root.join("objects"))?.sync_all()?;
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
            TabChange::RestoreRetained(at) => {
                let mut tab = require_tab(path, at)?;
                self.check_peer_work(at.id, true)?;
                check_capacity(path, at.session)?;
                let TabKind::Scratch { recovery, .. } = &mut tab.kind else {
                    return Err(stale_tab());
                };
                if !*recovery {
                    return Err(stale_tab());
                }
                *recovery = false;
                // It arrives as the last tab, not where it stood before the
                // upgrade that retained it.
                tab.order = next_order(path, at.session)?;
                tab.membership = generation;
                let mut session = require_session(path, at.session)?;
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
            sessions: session
                .into_iter()
                .map(|session| SessionUpdate {
                    replaces: Some(session.id),
                    session,
                })
                .collect(),
            tabs: tab.into_iter().collect(),
            ..Update::default()
        })
    }

    pub(super) fn install_kind(
        &self,
        kind: NewTab,
        generation: u64,
    ) -> io::Result<(TabKind, Option<SavedView>)> {
        Ok(match kind {
            NewTab::Named(path) => (
                TabKind::Named {
                    path,
                    diagnostic: String::new(),
                },
                None,
            ),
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
                let ScratchCheckpoint {
                    staged,
                    object,
                    len,
                    format,
                } = checkpoint;
                let destination = self.options.object_path(self.instance, object);
                staged
                    .persist_noclobber(destination)
                    .map_err(|error| error.error)?;
                File::open(self.options.root.join("objects"))?.sync_all()?;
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

pub(super) fn require_session(path: &Path, id: Id) -> io::Result<Session> {
    for row in Reader::open(path)? {
        if let Record::Session(row) = row?
            && row.id == id
        {
            return Ok(row);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "Session no longer exists",
    ))
}

pub(super) fn require_tab(path: &Path, at: TabAuthority) -> io::Result<Tab> {
    find_tab(path, at.id)?
        .filter(|tab| TabAuthority::from(tab) == at)
        .ok_or_else(stale_tab)
}

pub(super) fn find_tab(path: &Path, id: Id) -> io::Result<Option<Tab>> {
    for row in Reader::open(path)? {
        if let Record::Tab(tab) = row?
            && tab.id == id
        {
            return Ok(Some(tab));
        }
    }
    Ok(None)
}

fn new_order(path: &Path, session: Id, id: Id, kind: &NewTab) -> io::Result<u64> {
    let mut order = 0;
    let mut ordinary = 0;
    for row in Reader::open(path)? {
        match row? {
            Record::Session(row) if row.id == id => {
                return Err(invalid("Tab identity already exists"));
            }
            Record::Tab(row) if row.id == id => return Err(invalid("Tab identity already exists")),
            Record::Group(row) if row.id == id => {
                return Err(invalid("Tab identity already exists"));
            }
            Record::Tab(row) if row.session == session => {
                order = order.max(order_after(row.order)?);
                ordinary += usize::from(!row.kind.is_retained());
            }
            _ => {}
        }
    }
    if ordinary == crate::TAB_LIMIT {
        return Err(io::Error::other(crate::OPEN_TAB_LIMIT.as_str()));
    }
    if let NewTab::Named(destination) = kind {
        check_path_duplicate(path, session, id, destination)?;
    }
    Ok(order)
}

/// The order value after `order`.
pub(super) fn order_after(order: u64) -> io::Result<u64> {
    order
        .checked_add(1)
        .ok_or_else(|| invalid("Tab ordering limit reached"))
}

/// The first order value above every row of the session, retained scratches
/// included.
fn next_order(path: &Path, session: Id) -> io::Result<u64> {
    let mut order = 0;
    for row in Reader::open(path)? {
        if let Record::Tab(row) = row?
            && row.session == session
        {
            order = order.max(order_after(row.order)?);
        }
    }
    Ok(order)
}

fn check_capacity(path: &Path, session: Id) -> io::Result<()> {
    let mut ordinary = 0;
    for row in Reader::open(path)? {
        if let Record::Tab(row) = row?
            && row.session == session
            && !matches!(row.kind, TabKind::Scratch { recovery: true, .. })
        {
            ordinary += 1;
        }
    }
    if ordinary >= crate::TAB_LIMIT {
        Err(io::Error::other(crate::OPEN_TAB_LIMIT.as_str()))
    } else {
        Ok(())
    }
}

pub(super) fn check_path_duplicate(
    path: &Path,
    session: Id,
    id: Id,
    destination: &Path,
) -> io::Result<()> {
    for row in Reader::open(path)? {
        if let Record::Tab(row) = row?
            && row.session == session
            && row.id != id
            && matches!(row.kind, TabKind::Named { path, .. } if path.as_os_str() == destination.as_os_str())
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "This path already has a tab in the session",
            ));
        }
    }
    Ok(())
}

fn stale_tab() -> io::Error {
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
        profile::{transact, transact_tab},
    };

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
            "Another window is capturing Stdin. Stop it in that window."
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
        let row = |registry: &Registry, id: Id| find_tab(&registry.path(), id).unwrap().unwrap();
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
}
