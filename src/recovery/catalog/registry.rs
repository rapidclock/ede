//! Serialized profile membership transactions and acknowledgement recovery.

use super::{
    Folder, FolderPanel, Group, Id, Options, Placement, Publication, Receipt, Record, Session, Tab,
    backup, folder,
    image::Image,
    invalid,
    journal::{Key, Operation},
    lock_file, next_generation, open_registry, private_directory, private_open,
    records::Records,
    try_lock, unlock, upgrade_locked, valid_custom_name,
};
use crate::{
    document::Cancellation,
    recovery::{Lock, PAGE_ENTRIES, try_lock_file},
    ssh::address::Server,
};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, DirBuilder, File},
    io,
    ops::{Deref, DerefMut},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};
use unicase::UniCase;

mod closing;
pub(crate) use closing::{
    Approved, ChooseAgain, CloseBatch, CloseSurvey, KeptElsewhere, OtherKept,
};
mod deletion;
mod kept;
pub(crate) use kept::{KeptCheckpoint, KeptId};
mod maintenance;
use maintenance::Held;
pub(super) use maintenance::refuse_older;
mod movement;
pub(crate) use movement::{MoveBatch, MoveItem, MovedGroup, blocked_move};
mod placement;
pub(crate) use placement::{PlaceBatch, PlaceTab, PlaceTo, PlacementError, Section, Tabs};
mod retarget;
pub(crate) use retarget::{Renamed, Resolved, Spellings, rebase};
mod tabs;
mod takeover;
pub(crate) use takeover::{Recovered, RecoveredEdits, Sought, WithEdits};
mod work;
pub(crate) use tabs::{
    CatalogView, DeadStream, FileBatch, NewTab, ObjectWriter, ScratchCheckpoint, TabAuthority,
    TabChange, ViewBatch,
};
pub(crate) use work::Work;

/// How long an Instance that ends waits for the others to let go of the
/// registry lock.
const EXIT_WAIT: Duration = Duration::from_secs(1);

/// The profile's catalog as this Instance has it in memory, and the lock that
/// all Instances of the profile share. Nobody reads or changes the file
/// without the lock.
struct Catalog {
    options: Options,
    lock: File,
    image: Mutex<Image>,
}

/// The catalog while this Instance has the registry lock.
struct Locked<'a> {
    image: MutexGuard<'a, Image>,
    _lock: Lock<'a>,
}

impl Catalog {
    /// Take the lock and read what other Instances have changed.
    ///
    /// It may be that the disk has not confirmed that yet, so nothing can be
    /// done on the strength of it but look: use [`Self::verify`] for the rest.
    fn observe(&self) -> io::Result<Locked<'_>> {
        let mut catalog = self.locked(self.lock()?);
        catalog.catch_up(&self.options)?;
        Ok(catalog)
    }

    /// Take the lock and read what other Instances have changed. What this
    /// returns survives a crash of the computer.
    fn verify(&self) -> io::Result<Locked<'_>> {
        let mut catalog = self.observe()?;
        catalog.confirm(&self.options)?;
        Ok(catalog)
    }

    /// Take the lock for what does not depend on the catalog.
    fn lock(&self) -> io::Result<Lock<'_>> {
        lock_file(&self.lock, &Cancellation::default())
    }

    fn locked<'a>(&'a self, lock: Lock<'a>) -> Locked<'a> {
        Locked {
            image: self.image.lock().unwrap(),
            _lock: lock,
        }
    }
}

impl Deref for Locked<'_> {
    type Target = Image;

    fn deref(&self) -> &Image {
        &self.image
    }
}

impl DerefMut for Locked<'_> {
    fn deref_mut(&mut self) -> &mut Image {
        &mut self.image
    }
}

/// One registration per worker. The lease protects the receipt while the instance lives.
pub(crate) struct Registry {
    options: Options,
    catalog: Catalog,
    instance: Id,
    lease: File,
    uncertain: Option<Id>,
    published_tabs: Option<(Id, Vec<Tab>)>,
    /// The files that the last publication could not add, by request.
    refused_files: Option<(Id, Vec<(Id, io::Error)>)>,
    /// The group the last publication created, by request.
    created_group: Option<(Id, Id)>,
    /// What the last publication did to the group it moved, by request.
    moved_group: Option<(Id, MovedGroup)>,
    obsolete_objects: Vec<Held>,
    protected_receipt: Option<Id>,
    /// A rename on disk that stands although its change is open or lost (see
    /// [`Self::stand_by_rename`]).
    renamed: Option<(Spellings, Option<Server>)>,
    state: work::State,
    /// The list of the unsaved edits in this Instance.
    backup: Arc<backup::List>,
    /// What became of those of Instances that have ended.
    news: takeover::News,
    /// Tests only: for the others it has been killed.
    #[cfg(test)]
    pub(crate) seems_dead: bool,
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

/// Each is prepared from the catalog as all Instances have it, once the disk has
/// confirmed that, and refused when it no longer fits.
pub(crate) enum Change {
    /// Create a session and attach this window to it. A blank name uses the
    /// generated `Session N` label, or for a folder session the folder's
    /// unique derived name.
    Create {
        name: String,
        folder: Option<PathBuf>,
        server: Option<Server>,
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
    /// Open several files as tabs of one session.
    Files(FileBatch),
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
    /// or inside one of them, in any session on `server` (or on this
    /// computer), follows it. The rows keep their membership; see
    /// [`retarget`].
    RetargetPaths {
        spellings: Spellings,
        server: Option<Server>,
    },
}

/// A change that is in the catalog without the disk's confirmation keeps its
/// request and its local work alive.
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

    /// Join the profile, or refuse while an ede runs that cannot read what
    /// this one writes.
    pub(crate) fn open(options: Options) -> io::Result<Self> {
        let lock = open_registry(&options)?;
        let guard = lock_file(&lock, &Cancellation::default())?;
        let instances = options.root.join("instances");
        private_directory(&instances)?;
        maintenance::refuse_older(&instances)?;
        upgrade_locked(&options)?;
        let mut image = Image::load(&options)?;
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
        maintenance::write_format(&directory)?;
        maintenance::create_work(&options, &directory)?;
        // From here on older versions refuse the catalog.
        image.start_journal(&options);
        if let Err(error) = image.confirm(&options) {
            let _ = maintenance::remove_work(&options, &directory, &HashSet::new());
            let _ = maintenance::remove_instance(&options, instance);
            return Err(error);
        }
        // Before anything is cleaned up. What is left of an Instance after that is
        // found below.
        let mut news = takeover::News::default();
        takeover::take_over(&options, &mut image, instance, &mut news);
        // A cleanup error preserves the verified catalog and can be retried on next attach.
        let mut dead = Vec::new();
        // Not when the disk can still lose what was taken over.
        if image.is_confirmed() {
            let _ = maintenance::sweep(&options, image.records(), instance, &mut dead);
        }
        drop(guard);
        maintenance::remove_dead(options.clone(), dead);
        let backup = Arc::new(backup::List::new(options.clone(), directory));
        Ok(Self {
            catalog: Catalog {
                options: options.clone(),
                lock,
                image: Mutex::new(image),
            },
            options,
            instance,
            lease,
            uncertain: None,
            published_tabs: None,
            refused_files: None,
            created_group: None,
            moved_group: None,
            obsolete_objects: Vec::new(),
            protected_receipt: None,
            renamed: None,
            state: work::State::default(),
            backup,
            news,
            #[cfg(test)]
            seems_dead: false,
        })
    }

    /// List a bounded page in creation order, with default first.
    pub(crate) fn page(&self, after: Option<Cursor>) -> io::Result<Vec<Session>> {
        let catalog = self.catalog.verify()?;
        let rows = catalog.records().sessions();
        let mut page: Vec<_> = rows
            .filter(|session| after.is_none_or(|after| session.cursor() > after))
            .collect();
        page.sort_unstable_by_key(|session| session.cursor());
        Ok(page.into_iter().take(PAGE_ENTRIES).cloned().collect())
    }

    /// Publish a change once. When the disk does not confirm it, the request
    /// is kept, and so is the local work.
    pub(crate) fn change(&mut self, request: Id, change: Change) -> io::Result<ChangeStatus> {
        if request == Id::default() || self.uncertain.is_some_and(|pending| pending != request) {
            return Err(invalid("Resolve the pending session publication first"));
        }
        let mut catalog = match self.catalog.verify() {
            Ok(catalog) => catalog,
            Err(error) if self.uncertain == Some(request) => {
                return Ok(ChangeStatus::Uncertain { request, error });
            }
            Err(error) => return Err(error),
        };
        if let Some(receipt) = self.receipt(&catalog, request) {
            self.uncertain = None;
            self.protected_receipt = None;
            return Ok(ChangeStatus::Committed(receipt.generation));
        }
        // Otherwise the disk did not keep the first attempt, and nobody has it.
        self.uncertain = None;
        self.protected_receipt = None;
        self.obsolete_objects.clear();
        let news = &mut self.news;
        let rest = takeover::take_over(&self.options, &mut catalog, self.instance, news);
        maintenance::remove_dead(self.options.clone(), rest.dead);
        if let Some(error) = rest.stuck {
            return Err(error);
        }
        catalog.confirm(&self.options)?;
        let generation = next_generation(catalog.generation())?;
        let rows = catalog.records();
        let update = match change {
            Change::Tab(change) => self.prepare_tab(rows, generation, change)?,
            Change::Files(batch) => self.prepare_files(rows, generation, batch)?,
            Change::Views(batch) => Self::prepare_views(rows, batch)?,
            Change::Move(batch) => self.prepare_move(rows, generation, batch)?,
            Change::Close(batch) => self.prepare_close(rows, generation, batch)?,
            Change::RetargetPaths { spellings, server } => {
                self.prepare_retarget(rows, server.as_ref(), &spellings)?
            }
            Change::Place(batch) => placement::prepare_place(rows, generation, batch)?,
            Change::Dissolve { session, section } => {
                placement::prepare_dissolve(rows, session, section)?
            }
            Change::RenameGroup {
                session,
                id,
                expected_name,
                name,
            } => placement::prepare_rename(rows, session, id, &expected_name, &name)?,
            Change::GroupView { session, collapsed } => {
                placement::prepare_group_view(rows, session, &collapsed)?
            }
            change => Update {
                sessions: vec![prepare_session(rows, generation, change)?],
                ..Update::default()
            },
        };
        let receipt = Receipt {
            instance: self.instance,
            request,
            generation,
        };
        let mut operations = update.operations(rows);
        let instances = self.options.root.join("instances");
        for old in rows.receipts() {
            if old.instance != self.instance && !instance_is_live(&instances, old.instance)? {
                operations.push(Operation::Remove(Key::Receipt(old.instance)));
            }
        }
        operations.push(Operation::Put(Record::Receipt(receipt)));
        let obsolete = update.obsolete_objects(rows);
        // Not in measurements, which run in a release build.
        #[cfg(test)]
        let expected =
            cfg!(debug_assertions).then(|| ede_0_4::rewritten(rows, &update, receipt, &instances));
        let outcome = match catalog.publish(&self.options, &operations) {
            Ok(outcome) => outcome,
            Err(error) => {
                // Nobody has the change, so nothing names its texts.
                let texts = update
                    .tabs
                    .iter()
                    .filter_map(|tab| tab.replacement.as_ref());
                let texts = texts.flat_map(maintenance::objects_of);
                let texts = texts.map(|(creator, object)| Held::Object(creator, object));
                let texts = texts.collect();
                maintenance::reclaim(&self.options, catalog.records(), texts);
                return Err(error);
            }
        };
        #[cfg(test)]
        if let Some(expected) = expected {
            assert!(
                expected.iter().eq(catalog.records().iter()),
                "ede 0.4 would have written {expected:#?}"
            );
        }
        self.published_tabs = Some((
            request,
            update
                .tabs
                .into_iter()
                .filter_map(|tab| tab.replacement)
                .collect(),
        ));
        self.refused_files = Some((request, update.refused_files));
        self.created_group = update.created_group.map(|group| (request, group.id));
        self.moved_group = update.moved_group.map(|group| (request, group));
        self.obsolete_objects = obsolete;
        match outcome {
            Publication::Confirmed => {
                let objects = std::mem::take(&mut self.obsolete_objects);
                maintenance::reclaim(&self.options, catalog.records(), objects);
                Ok(ChangeStatus::Committed(generation))
            }
            Publication::Uncertain(error) => {
                self.uncertain = Some(request);
                Ok(ChangeStatus::Uncertain { request, error })
            }
        }
    }

    /// This Instance's receipt for `request`, if the catalog has it.
    fn receipt(&self, catalog: &Image, request: Id) -> Option<Receipt> {
        let receipt = catalog.records().receipt(self.instance)?;
        (receipt.request == request).then_some(*receipt)
    }

    /// Recheck the exact receipt without replaying the operation or preparing a new object.
    ///
    /// After an error the request is still [`Self::pending`], or it is not and
    /// the change was not made: the disk did not keep it, and nobody has it.
    pub(crate) fn resolve(&mut self, request: Id) -> io::Result<u64> {
        let catalog = self.catalog.verify()?;
        let Some(receipt) = self.receipt(&catalog, request) else {
            drop(catalog);
            self.give_up(request);
            return Err(io::Error::other("The disk did not keep the change"));
        };
        self.uncertain = None;
        self.protected_receipt = None;
        self.renamed = None;
        let objects = std::mem::take(&mut self.obsolete_objects);
        maintenance::reclaim(&self.options, catalog.records(), objects);
        Ok(receipt.generation)
    }

    /// The generation of this request when the catalog has it and only the
    /// disk has not confirmed it. It is made for every reader then, and must
    /// not be repeated.
    pub(crate) fn unconfirmed(&mut self, request: Id) -> Option<u64> {
        if self.uncertain != Some(request) {
            return None;
        }
        let catalog = self.catalog.observe().ok()?;
        let receipt = self.receipt(&catalog, request);
        drop(catalog);
        if receipt.is_none() {
            self.give_up(request);
        }
        Some(receipt?.generation)
    }

    /// Forget a change that was open and that the catalog does not have. What
    /// it would have replaced stays in use.
    fn give_up(&mut self, request: Id) {
        if self.uncertain == Some(request) {
            self.uncertain = None;
            self.protected_receipt = None;
            self.obsolete_objects.clear();
        }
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

    /// The files of a [`Change::Files`] publication that got no tab, by the ID
    /// that the tab would have had, each with the reason.
    pub(crate) fn take_refused_files(&mut self, request: Id) -> Vec<(Id, io::Error)> {
        let refused = self.refused_files.take_if(|(of, _)| *of == request);
        refused.map_or_else(Vec::new, |(_, files)| files)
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

    /// The records in the catalog file, for tests.
    #[cfg(test)]
    fn saved(&self) -> Records {
        let mut records = Records::default();
        for row in super::Reader::open(&self.options.root.join("catalog")).unwrap() {
            records.push(row.unwrap()).unwrap();
        }
        records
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

    /// The list of the unsaved edits in this Instance that are backed up.
    pub(crate) fn backup(&self) -> &Arc<backup::List> {
        &self.backup
    }

    /// End as after `kill -9`: nothing is removed.
    #[cfg(test)]
    pub(crate) fn kill(self) {
        let mut ended = std::mem::ManuallyDrop::new(self);
        ended.seem_dead();
    }

    /// For the others it is as if this Instance had been killed. It has to be
    /// forgotten then, and the thread of a profile does so when it ends.
    #[cfg(test)]
    pub(crate) fn seem_dead(&mut self) {
        unlock(&self.lease);
        self.seems_dead = true;
    }
}

impl Drop for Registry {
    /// Take this Instance's folder out of the profile. What cannot be removed
    /// is left to the next start.
    ///
    /// The working files go first, while the lease still says that the
    /// Instance runs and without the registry lock, so that others need not
    /// wait however much there is to remove.
    ///
    /// The last Instance to end leaves the catalog in the form that older
    /// versions read. Without the lock, or after a crash, it keeps the other
    /// one until ede has been started and quit again.
    ///
    /// When there are unsaved edits about which nobody has decided, they stay with
    /// their list until another Instance takes them over.
    fn drop(&mut self) {
        let left = self.backup.close();
        if left.is_none() {
            let _ = self.backup.remove();
        }
        let spared = left.as_ref().cloned().unwrap_or_default();
        let _ = maintenance::remove_work(&self.options, &self.directory(), &spared);
        let deadline = Instant::now() + EXIT_WAIT;
        while let Ok(lock) = try_lock_file(&self.catalog.lock) {
            let Some(lock) = lock else {
                if Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
                break;
            };
            let instances = self.options.root.join("instances");
            // After a panic part way through a change the Image may be neither
            // what was before nor after it.
            if left.is_none()
                && let Ok(image) = self.catalog.image.get_mut()
                && maintenance::is_alone(&instances, self.instance)
                && image.catch_up(&self.options).is_ok()
            {
                let _ = image.put_to_rest(&self.options);
            }
            if left.is_none() {
                let _ = maintenance::remove_instance(&self.options, self.instance);
            }
            drop(lock);
            break;
        }
        unlock(&self.lease);
    }
}

impl Session {
    pub(crate) fn cursor(&self) -> Cursor {
        Cursor(self.ordinal != 0, self.created, self.ordinal, self.id)
    }

    /// The name as the user sees it, with the server that the session is on.
    pub(crate) fn label(&self) -> String {
        let mut label = self.name.clone().unwrap_or_else(|| {
            if self.ordinal == 0 {
                "default".into()
            } else {
                format!("Session {}", self.ordinal)
            }
        });
        if let Some(server) = &self.server {
            label.push_str(SERVER_FOLLOWS);
            label.push_str(&server.to_string());
        }
        label
    }
}

/// What stands between a session's name and its server.
pub(crate) const SERVER_FOLLOWS: &str = " @ ";

/// What a change replaces, adds and removes. Rows it does not name are kept,
/// except that a group left without tabs is always removed.
#[derive(Default)]
struct Update {
    /// New sessions, and existing ones with new contents, matched by ID.
    sessions: Vec<Session>,
    tabs: Vec<TabUpdate>,
    /// Existing groups with new contents, matched by ID.
    groups: Vec<Group>,
    created_group: Option<Group>,
    /// How to report the group that a move takes to another session.
    moved_group: Option<MovedGroup>,
    /// A closed session whose record is omitted from the next generation.
    removed: Option<Id>,
    /// What a [`Change::Files`] leaves out.
    refused_files: Vec<(Id, io::Error)>,
}

impl Update {
    /// What this makes of `rows`, except for the receipt.
    ///
    /// The order is the one in which ede 0.4 wrote them. Sessions stay where
    /// they are and new ones follow at the end. Then come the changed groups
    /// and then the changed tabs, so that a reader finds a session's record
    /// before everything that belongs to it.
    fn operations(&self, rows: &Records) -> Vec<Operation> {
        let mut operations = Vec::new();
        // By how many tabs each group that is touched grows or shrinks.
        let mut members: HashMap<(Id, Id), isize> = HashMap::new();
        let mut count = |tab: &Tab, by| {
            if let Placement::Group(group) = tab.placement {
                *members.entry((tab.session, group)).or_default() += by;
            }
        };
        for tab in &self.tabs {
            if let Some(old) = tab.replaces.and_then(|id| rows.tab(id)) {
                count(old, -1);
                if tab.replacement.is_none() {
                    operations.push(Operation::Remove(Key::Tab(old.id)));
                }
            }
            if let Some(new) = &tab.replacement {
                count(new, 1);
            }
        }
        let is_occupied = |session, group| {
            let change = members.get(&(session, group)).copied().unwrap_or(0);
            rows.members(session, group).cast_signed() + change > 0
        };
        let groups = self.groups.iter().chain(&self.created_group);
        let groups: Vec<_> = groups
            .filter(|group| is_occupied(group.session, group.id))
            .collect();
        // Whatever took a group's last tab away also takes the group.
        for (session, group) in members.keys().copied() {
            if !is_occupied(session, group)
                && !groups.iter().any(|changed| changed.id == group)
                && rows.is_taken(group)
            {
                operations.push(Operation::Remove(Key::Group(group)));
            }
        }
        if let Some(session) = self.removed {
            operations.push(Operation::Remove(Key::Session(session)));
        }
        let tabs = self.tabs.iter().filter_map(|tab| tab.replacement.as_ref());
        operations.extend(
            self.sessions
                .iter()
                .map(|session| Record::Session(session.clone()))
                .chain(groups.into_iter().map(|group| Record::Group(group.clone())))
                .chain(tabs.map(|tab| Record::Tab(tab.clone())))
                .map(Operation::Put),
        );
        operations
    }

    /// What the replaced tabs keep in the profile and their replacements do not.
    fn obsolete_objects(&self, rows: &Records) -> Vec<Held> {
        self.tabs
            .iter()
            .filter_map(|tab| Some((rows.tab(tab.replaces?)?, tab.replacement.as_ref())))
            .flat_map(|(old, new)| {
                let new: Vec<_> = new.into_iter().flat_map(maintenance::held_by).collect();
                maintenance::held_by(old).filter(move |old| !new.contains(old))
            })
            .collect()
    }
}

struct TabUpdate {
    replaces: Option<Id>,
    replacement: Option<Tab>,
}

fn prepare_session(rows: &Records, generation: u64, change: Change) -> io::Result<Session> {
    if let Change::FolderPanel { id, mut panel } = change {
        let previous = tabs::require_session(rows, id)?;
        let Some(folder) = previous.folder else {
            return Err(invalid("Not a folder session"));
        };
        panel.bound();
        return Ok(Session {
            folder: Some(Folder { panel, ..folder }),
            ..previous
        });
    }
    let (target, expected, name, folder, server) = match change {
        Change::Create {
            name,
            folder,
            server,
        } => (None, None, name, folder, server),
        Change::Rename {
            id,
            expected_name,
            name,
        } => {
            let server = rows.session(id).and_then(|session| session.server.clone());
            (Some(id), expected_name, name, None, server)
        }
        Change::FolderPanel { .. } => unreachable!("handled above"),
        Change::Tab(_)
        | Change::Files(_)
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
    if server.is_some()
        && let Some(name) = &name
        && name.contains(SERVER_FOLLOWS)
    {
        return Err(invalid(
            "A Session's name cannot contain \" @ \". ede adds the server's name itself.",
        ));
    }
    let mut highest = 0u64;
    let mut previous = None;
    let mut others = Vec::new();
    for session in rows.sessions() {
        highest = highest.max(session.ordinal);
        if target == Some(session.id) {
            previous = Some(session.clone());
        } else if let Some(existing) = &session.name {
            if name
                .as_ref()
                .is_some_and(|proposed| UniCase::new(proposed) == UniCase::new(existing))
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
    Ok(if target.is_some() {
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
        let id = fresh_id(rows)?;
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
            server,
        }
    })
}

/// An ID no session, tab or group of the catalog has.
fn fresh_id(rows: &Records) -> io::Result<Id> {
    loop {
        let candidate = Id::fresh()?;
        if !rows.is_taken(candidate) {
            return Ok(candidate);
        }
    }
}

fn instance_directory(instances: &Path, instance: Id) -> PathBuf {
    instances.join(format!("{:032x}", instance.0))
}

/// Whether the Instance runs: it holds the lock on its lease until it ends.
pub(super) fn instance_is_live(instances: &Path, instance: Id) -> io::Result<bool> {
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

#[cfg(test)]
mod ede_0_4;
#[cfg(test)]
pub(crate) mod many;
#[cfg(test)]
mod server_tests;
#[cfg(test)]
mod store_tests;
