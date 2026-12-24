//! Serialized profile membership transactions and acknowledgement recovery.

use super::{
    Folder, FolderPanel, Group, Id, Options, Placement, Publication, Reader, Receipt, Record,
    Session, Tab, audit, folder, invalid, lock_file, next_generation, open_registry,
    private_directory, private_open, publish, synchronize, try_lock, unlock, upgrade_locked,
    valid_custom_name,
};
use crate::{document::Cancellation, recovery::PAGE_ENTRIES};
use std::{
    collections::HashSet,
    fs::{self, DirBuilder, File},
    io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};
use unicase::UniCase;

mod closing;
pub(crate) use closing::{ChooseAgain, CloseBatch, CloseSurvey, KeptElsewhere};
mod deletion;
mod maintenance;
mod movement;
pub(crate) use movement::{MoveBatch, MoveItem, MovedGroup, blocked_move};
mod placement;
pub(crate) use placement::{PlaceBatch, PlaceTab, PlaceTo, PlacementError, Section, Tabs};
mod retarget;
pub(crate) use retarget::{Renamed, rebase};
mod tabs;
mod work;
pub(crate) use tabs::{
    CatalogView, NewTab, ObjectWriter, ScratchCheckpoint, TabAuthority, TabChange, ViewBatch,
};
pub(crate) use work::Work;

/// One registration per worker. The lease protects the receipt while the instance lives.
pub(crate) struct Registry {
    options: Options,
    lock: File,
    instance: Id,
    lease: File,
    uncertain: Option<Id>,
    published_tabs: Option<(Id, Vec<Tab>)>,
    /// The group the last publication created, by request.
    created_group: Option<(Id, Id)>,
    /// What the last publication did to the group it moved, by request.
    moved_group: Option<(Id, MovedGroup)>,
    obsolete_objects: Vec<(Id, Id)>,
    protected_receipt: Option<Id>,
    state: work::State,
}

/// A session-list cursor is stable across metadata updates and ordinal reuse.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Cursor(bool, u64, u64, Id);

#[cfg(test)]
impl Cursor {
    /// A page cursor for interface tests that never query the registry.
    pub(crate) fn sample() -> Self {
        Self(false, 0, 0, Id::fresh().unwrap())
    }
}

/// Mutations are authorized against a freshly opened and verified catalog.
pub(crate) enum Change {
    /// Create a session and attach this window to it. A blank name uses the
    /// generated `Session N` label, or for a folder session the folder's
    /// unique derived name.
    Create {
        name: String,
        folder: Option<PathBuf>,
    },
    Rename {
        id: Id,
        expected_name: Option<String>,
        name: String,
    },
    /// Replace a folder session's saved side panel state. The last write wins.
    FolderPanel {
        id: Id,
        panel: FolderPanel,
    },
    Tab(TabChange),
    /// The focus and tab views of a session a window is leaving.
    Views(ViewBatch),
    Move(MoveBatch),
    Close(CloseBatch),
    /// Pin, unpin, group or ungroup tabs of one session. Like every change
    /// to pins and groups, it leaves all membership revisions alone, so work
    /// that a window has admitted on those tabs stays valid.
    Place(PlaceBatch),
    /// Ungroup every tab the catalog has in a section: Unpin All, Ungroup All.
    Dissolve {
        session: Id,
        section: Section,
    },
    RenameGroup {
        session: Id,
        id: Id,
        expected_name: String,
        name: String,
    },
    /// Save which groups a window shows collapsed. Groups that no longer
    /// exist are skipped, and the last write wins.
    GroupView {
        session: Id,
        collapsed: Vec<(Id, bool)>,
    },
    /// A file or folder was renamed. `spellings` holds every absolute
    /// spelling of its old path that a tab uses, each with the path that
    /// replaces it (see [`Registry::check_retarget`]): every named tab at
    /// or inside one of them, in any session, follows it. The rows keep
    /// their membership; see [`retarget`].
    RetargetPaths {
        spellings: Vec<(PathBuf, PathBuf)>,
    },
}

/// A post-rename failure keeps the original request and its local work alive.
#[derive(Debug)]
pub(crate) enum ChangeStatus {
    Committed(u64),
    Uncertain { request: Id, error: io::Error },
}

impl Registry {
    pub(crate) fn pending(&self) -> Option<Id> {
        self.uncertain
    }

    pub(crate) fn protect_receipt(&mut self, request: Id) {
        if self.uncertain == Some(request) {
            self.protected_receipt = Some(request);
        }
    }

    pub(crate) fn receipt_is_protected(&self, request: Id) -> bool {
        self.protected_receipt == Some(request)
    }

    pub(crate) fn open(options: Options) -> io::Result<Self> {
        let lock = open_registry(&options)?;
        let guard = lock_file(&lock, &Cancellation::default())?;
        upgrade_locked(&options)?;
        let instances = options.root.join("instances");
        private_directory(&instances)?;
        let (instance, directory) = loop {
            let instance = Id::fresh()?;
            let directory = instance_directory(&instances, instance);
            match DirBuilder::new().mode(0o700).create(&directory) {
                Ok(()) => break (instance, directory),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        };
        let lease = private_open(&directory.join("lease"), true)?;
        if !try_lock(&lease)? {
            return Err(invalid("New session instance lease was already held"));
        }
        maintenance::create_work(&options, &directory)?;
        // A cleanup error preserves the verified catalog and can be retried on next attach.
        let mut dead = Vec::new();
        let _ = maintenance::sweep(&options, instance, &mut dead);
        drop(guard);
        maintenance::remove_dead(options.clone(), dead);
        Ok(Self {
            options,
            lock,
            instance,
            lease,
            uncertain: None,
            published_tabs: None,
            created_group: None,
            moved_group: None,
            obsolete_objects: Vec::new(),
            protected_receipt: None,
            state: work::State::default(),
        })
    }

    /// List a bounded page in creation order, with default first.
    pub(crate) fn page(&self, after: Option<Cursor>) -> io::Result<Vec<Session>> {
        let _guard = lock_file(&self.lock, &Cancellation::default())?;
        let path = self.path();
        self.verify(&path)?;
        let mut page = Vec::with_capacity(PAGE_ENTRIES);
        for row in Reader::open(&path)? {
            let Record::Session(session) = row? else {
                continue;
            };
            let key = session.cursor();
            if after.is_some_and(|after| key <= after) {
                continue;
            }
            let index = page.partition_point(|row: &Session| row.cursor() < key);
            if index < PAGE_ENTRIES {
                if page.len() == PAGE_ENTRIES {
                    page.pop();
                }
                page.insert(index, session);
            }
        }
        Ok(page)
    }

    /// Publish a change once. A directory-sync failure retains the original request ID.
    pub(crate) fn change(&mut self, request: Id, change: Change) -> io::Result<ChangeStatus> {
        if request == Id::default() || self.uncertain.is_some_and(|pending| pending != request) {
            return Err(invalid("Resolve the pending session publication first"));
        }
        let path = self.path();
        let lock = &self.lock;
        let (_guard, generation, receipt) = match (|| {
            let guard = lock_file(lock, &Cancellation::default())?;
            let generation = self.verify(&path)?;
            let receipt = self.receipt(&path, request)?;
            Ok((guard, generation, receipt))
        })() {
            Ok(result) => result,
            Err(error) if self.uncertain == Some(request) => {
                return Ok(ChangeStatus::Uncertain { request, error });
            }
            Err(error) => return Err(error),
        };
        if let Some(receipt) = receipt {
            self.uncertain = None;
            self.protected_receipt = None;
            return Ok(ChangeStatus::Committed(receipt.generation));
        }
        if self.uncertain.is_some() {
            return Ok(ChangeStatus::Uncertain {
                request,
                error: io::Error::other("Session publication receipt is missing"),
            });
        }
        let generation = next_generation(generation)?;
        let update = match change {
            Change::Tab(change) => self.prepare_tab(&path, generation, change)?,
            Change::Views(batch) => Self::prepare_views(&path, batch)?,
            Change::Move(batch) => self.prepare_move(&path, generation, batch)?,
            Change::Close(batch) => self.prepare_close(&path, generation, batch)?,
            Change::RetargetPaths { spellings } => self.prepare_retarget(&path, &spellings)?,
            Change::Place(batch) => placement::prepare_place(&path, generation, batch)?,
            Change::Dissolve { session, section } => {
                placement::prepare_dissolve(&path, session, section)?
            }
            Change::RenameGroup {
                session,
                id,
                expected_name,
                name,
            } => placement::prepare_rename(&path, session, id, &expected_name, &name)?,
            Change::GroupView { session, collapsed } => {
                placement::prepare_group_view(&path, session, &collapsed)?
            }
            change => Update {
                sessions: vec![prepare_session(&path, generation, change)?],
                ..Update::default()
            },
        };
        // Whatever took a group's last tab away also takes the group.
        let occupied = update.occupied_groups(&path)?;
        let mut obsolete = Vec::new();
        if update.tabs.iter().any(|tab| tab.replaces.is_some()) {
            for row in Reader::open(&path)? {
                if let Record::Tab(old) = row?
                    && let Some(object) = maintenance::object_of(&old)
                    && let Some(tab) = update.tabs.iter().find(|t| t.replaces == Some(old.id))
                    && tab.replacement.as_ref().and_then(maintenance::object_of) != Some(object)
                {
                    obsolete.push(object);
                }
            }
        }
        let receipt = Receipt {
            instance: self.instance,
            request,
            generation,
        };

        let instances = self.options.root.join("instances");
        let rows = Reader::open(&path)?.filter_map(|row| match row {
            Ok(Record::Receipt(old)) if old.instance == self.instance => None,
            Ok(Record::Receipt(old)) => match instance_is_live(&instances, old.instance) {
                Ok(true) => Some(Ok(Record::Receipt(old))),
                Ok(false) => None,
                Err(error) => Some(Err(error)),
            },
            Ok(Record::Session(old)) if update.removed == Some(old.id) => None,
            Ok(Record::Session(old)) => Some(Ok(Record::Session(
                update
                    .sessions
                    .iter()
                    .find(|s| s.replaces == Some(old.id))
                    .map_or(old, |s| s.session.clone()),
            ))),
            Ok(Record::Tab(old)) if update.tabs.iter().any(|t| t.replaces == Some(old.id)) => None,
            Ok(Record::Group(old))
                if !occupied.contains(&old.id) || update.groups.iter().any(|g| g.id == old.id) =>
            {
                None
            }
            row => Some(row),
        });
        // Append replacements after their owning sessions, including moves to newer sessions.
        // A reader that looks for one session's rows starts at its record.
        let created = update
            .sessions
            .iter()
            .filter(|s| s.replaces.is_none())
            .map(|s| Ok(Record::Session(s.session.clone())));
        let published: Vec<_> = update
            .tabs
            .iter()
            .filter_map(|t| t.replacement.clone())
            .collect();
        let groups = update.groups.iter().chain(&update.created_group);
        let groups = groups.filter(|group| occupied.contains(&group.id));
        let rows = rows
            .chain(created)
            .chain(groups.map(|g| Ok(Record::Group(g.clone()))))
            .chain(published.iter().cloned().map(|t| Ok(Record::Tab(t))))
            .chain([Ok(Record::Receipt(receipt))]);
        let outcome = publish(&self.options, generation, rows)?;
        self.published_tabs = Some((request, published));
        self.created_group = update.created_group.map(|group| (request, group.id));
        self.moved_group = update.moved_group.map(|group| (request, group));
        self.obsolete_objects = obsolete;
        match outcome {
            Publication::Confirmed => {
                for object in self.obsolete_objects.drain(..) {
                    let _ = maintenance::reclaim(&self.options, &path, object);
                }
                Ok(ChangeStatus::Committed(generation))
            }
            Publication::Uncertain(error) => {
                self.uncertain = Some(request);
                Ok(ChangeStatus::Uncertain { request, error })
            }
        }
    }

    fn receipt(&self, path: &Path, request: Id) -> io::Result<Option<Receipt>> {
        for row in Reader::open(path)? {
            if let Record::Receipt(receipt) = row?
                && receipt.instance == self.instance
                && receipt.request == request
            {
                return Ok(Some(receipt));
            }
        }
        Ok(None)
    }

    /// Recheck the exact receipt without replaying the operation or preparing a new object.
    pub(crate) fn resolve(&mut self, request: Id) -> io::Result<u64> {
        let _guard = lock_file(&self.lock, &Cancellation::default())?;
        let path = self.path();
        self.verify(&path)?;
        let receipt = self
            .receipt(&path, request)?
            .ok_or_else(|| invalid("Session publication receipt is missing"))?;
        self.uncertain = None;
        self.protected_receipt = None;
        for object in self.obsolete_objects.drain(..) {
            let _ = maintenance::reclaim(&self.options, &path, object);
        }
        Ok(receipt.generation)
    }

    /// The generation of this request when the catalog has it and only its
    /// directory sync is open. It is made for every reader then, and must not be
    /// repeated.
    pub(crate) fn unconfirmed(&self, request: Id) -> Option<u64> {
        if self.uncertain != Some(request) {
            return None;
        }
        let receipt = self.receipt(&self.path(), request).ok()??;
        Some(receipt.generation)
    }

    /// Take the exact row built by this publication, even if a peer has already advanced it.
    pub(crate) fn published_tab(&self, request: Id) -> io::Result<Tab> {
        self.published_rows(request)?
            .first()
            .cloned()
            .ok_or_else(|| invalid("Missing acknowledged tab"))
    }

    pub(crate) fn published_rows(&self, request: Id) -> io::Result<&[Tab]> {
        self.published_tabs
            .as_ref()
            .filter(|(published, _)| *published == request)
            .map(|(_, tabs)| tabs.as_slice())
            .ok_or_else(|| invalid("Missing acknowledged tab publication"))
    }

    /// The group a [`PlaceTo::NewGroup`] publication created.
    pub(crate) fn published_group(&self, request: Id) -> io::Result<Id> {
        self.created_group
            .filter(|(published, _)| *published == request)
            .map(|(_, group)| group)
            .ok_or_else(|| invalid("Missing acknowledged tab group"))
    }

    /// What became of the group that this publication moved, if it moved one.
    pub(crate) fn moved_group(&self, request: Id) -> Option<&MovedGroup> {
        let (published, group) = self.moved_group.as_ref()?;
        (*published == request).then_some(group)
    }

    fn verify(&self, path: &Path) -> io::Result<u64> {
        let generation = audit::validate(path)?;
        synchronize(&self.options)?;
        Ok(generation)
    }

    fn path(&self) -> PathBuf {
        self.options.root.join("catalog")
    }

    /// This Instance's own folder. Its lease in there is locked while it runs.
    fn directory(&self) -> PathBuf {
        instance_directory(&self.options.root.join("instances"), self.instance)
    }

    /// Where this Instance keeps its working files: a folder that exists, and
    /// that only the user can enter, until the registry is dropped.
    pub(crate) fn work(&self) -> PathBuf {
        maintenance::work_folder(&self.directory())
    }
}

impl Drop for Registry {
    /// Take this Instance's folder out of the profile. What cannot be removed
    /// is left to the next start.
    ///
    /// The working files go first, while the lease still says that the
    /// Instance runs and without the registry lock, so that others need not
    /// wait however much there is to remove.
    fn drop(&mut self) {
        let _ = maintenance::remove_work(&self.options, &self.directory());
        if try_lock(&self.lock).unwrap_or(false) {
            let _ = maintenance::remove_instance(&self.options, self.instance);
            unlock(&self.lock);
        }
        unlock(&self.lease);
    }
}

impl Session {
    pub(crate) fn cursor(&self) -> Cursor {
        Cursor(self.ordinal != 0, self.created, self.ordinal, self.id)
    }

    pub(crate) fn label(&self) -> String {
        self.name.clone().unwrap_or_else(|| {
            if self.ordinal == 0 {
                "default".into()
            } else {
                format!("Session {}", self.ordinal)
            }
        })
    }
}

struct SessionUpdate {
    session: Session,
    replaces: Option<Id>,
}

/// What a change replaces, adds and removes. Rows it does not name are kept,
/// except that a group left without tabs is always removed.
#[derive(Default)]
struct Update {
    sessions: Vec<SessionUpdate>,
    tabs: Vec<TabUpdate>,
    /// Existing groups with new contents, matched by ID.
    groups: Vec<Group>,
    created_group: Option<Group>,
    /// How to report the group that a move takes to another session.
    moved_group: Option<MovedGroup>,
    /// A closed session whose record is omitted from the next generation.
    removed: Option<Id>,
}

impl Update {
    /// The groups that still have a tab once this update is applied.
    fn occupied_groups(&self, path: &Path) -> io::Result<HashSet<Id>> {
        let mut occupied = HashSet::new();
        let mut keep = |tab: &Tab| {
            if let Placement::Group(group) = tab.placement {
                occupied.insert(group);
            }
        };
        for row in Reader::open(path)? {
            if let Record::Tab(tab) = row?
                && !self.tabs.iter().any(|t| t.replaces == Some(tab.id))
            {
                keep(&tab);
            }
        }
        self.tabs
            .iter()
            .filter_map(|t| t.replacement.as_ref())
            .for_each(keep);
        Ok(occupied)
    }
}

struct TabUpdate {
    replaces: Option<Id>,
    replacement: Option<Tab>,
}

fn prepare_session(path: &Path, generation: u64, change: Change) -> io::Result<SessionUpdate> {
    if let Change::FolderPanel { id, mut panel } = change {
        let previous = tabs::require_session(path, id)?;
        let Some(folder) = previous.folder else {
            return Err(invalid("Not a folder session"));
        };
        panel.bound();
        return Ok(SessionUpdate {
            session: Session {
                folder: Some(Folder { panel, ..folder }),
                ..previous
            },
            replaces: Some(id),
        });
    }
    let (target, expected, name, folder) = match change {
        Change::Create { name, folder } => (None, None, name, folder),
        Change::Rename {
            id,
            expected_name,
            name,
        } => (Some(id), expected_name, name, None),
        Change::FolderPanel { .. } => unreachable!("handled above"),
        Change::Tab(_)
        | Change::Views(_)
        | Change::Move(_)
        | Change::Close(_)
        | Change::Place(_)
        | Change::Dissolve { .. }
        | Change::RenameGroup { .. }
        | Change::GroupView { .. }
        | Change::RetargetPaths { .. } => {
            unreachable!("tab and group mutations have their own preparation")
        }
    };
    let name = name.trim().to_owned();
    let name = if name.is_empty() {
        None
    } else if valid_custom_name(&name) {
        Some(name)
    } else {
        return Err(invalid("Invalid or reserved session name"));
    };
    let mut highest = 0u64;
    let mut previous = None;
    let mut others = Vec::new();
    for row in Reader::open(path)? {
        let Record::Session(session) = row? else {
            continue;
        };
        highest = highest.max(session.ordinal);
        if target == Some(session.id) {
            previous = Some(session);
        } else if let Some(existing) = session.name {
            if name
                .as_ref()
                .is_some_and(|proposed| UniCase::new(proposed.as_str()) == UniCase::new(&existing))
            {
                return Err(invalid("That session name is in use"));
            }
            others.push(existing);
        }
    }
    // A folder session without a custom name takes its folder's unique name.
    let folder_name = |root: &Path, name: Option<String>| {
        name.or_else(|| {
            Some(folder::unique_name(&folder::base_name(root), |candidate| {
                others
                    .iter()
                    .any(|other| UniCase::new(other.as_str()) == UniCase::new(candidate))
            }))
        })
    };
    let session = if target.is_some() {
        let previous = previous.ok_or_else(|| invalid("Session no longer exists"))?;
        if previous.ordinal == 0 {
            return Err(invalid("The default session cannot be renamed"));
        }
        if previous.name != expected {
            return Err(invalid("Session was renamed by another instance"));
        }
        let name = match &previous.folder {
            Some(folder) => folder_name(&folder.root, name),
            None => name,
        };
        Session { name, ..previous }
    } else {
        let ordinal = highest
            .checked_add(1)
            .ok_or_else(|| invalid("Session ordinal overflow"))?;
        let id = fresh_id(path)?;
        let folder = folder.map(|root| {
            if root.is_absolute() {
                Ok(Folder {
                    root,
                    panel: FolderPanel::default(),
                })
            } else {
                Err(invalid("A folder session needs an absolute folder path"))
            }
        });
        let folder = folder.transpose()?;
        let name = match &folder {
            Some(folder) => folder_name(&folder.root, name),
            None => name,
        };
        Session {
            id,
            ordinal,
            created: generation,
            name,
            membership: generation,
            focus: None,
            folder,
        }
    };
    Ok(SessionUpdate {
        session,
        replaces: target,
    })
}

/// An ID no session, tab or group of the catalog has.
fn fresh_id(path: &Path) -> io::Result<Id> {
    loop {
        let candidate = Id::fresh()?;
        let mut collision = false;
        for row in Reader::open(path)? {
            collision = match row? {
                Record::Session(session) => session.id == candidate,
                Record::Tab(tab) => tab.id == candidate,
                Record::Group(group) => group.id == candidate,
                Record::Receipt(_) => false,
            };
            if collision {
                break;
            }
        }
        if !collision {
            return Ok(candidate);
        }
    }
}

fn instance_directory(instances: &Path, instance: Id) -> PathBuf {
    instances.join(format!("{:032x}", instance.0))
}

fn instance_is_live(instances: &Path, instance: Id) -> io::Result<bool> {
    let directory = instance_directory(instances, instance);
    match fs::symlink_metadata(&directory) {
        Ok(meta) if !meta.is_dir() => return Err(invalid("Invalid session instance directory")),
        Ok(_) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    }
    let lease = match private_open(&directory.join("lease"), false) {
        Ok(lease) => lease,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if try_lock(&lease)? {
        unlock(&lease);
        Ok(false)
    } else {
        Ok(true)
    }
}
