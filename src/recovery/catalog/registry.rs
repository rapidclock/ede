//! Serialized profile membership transactions and acknowledgement recovery.

use super::{
    Id, Options, Publication, Reader, Receipt, Record, Session, Tab, audit, invalid, lock_file,
    next_generation, open_registry, private_directory, private_open, publish, synchronize,
    try_lock, unlock, upgrade_locked, valid_custom_name,
};
use crate::{document::Cancellation, recovery::PAGE_ENTRIES};
use std::{
    fs::{self, DirBuilder, File},
    io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};
use unicase::UniCase;

mod maintenance;
mod tabs;
mod work;
pub(crate) use tabs::{
    CatalogView, NewTab, ObjectWriter, ScratchCheckpoint, TabAuthority, TabChange,
};
pub(crate) use work::Work;

/// One registration per worker. The lease protects the receipt while the instance lives.
pub(crate) struct Registry {
    options: Options,
    lock: File,
    instance: Id,
    lease: File,
    uncertain: Option<Id>,
    published_tab: Option<(Id, Tab)>,
    obsolete_object: Option<(Id, Id)>,
    protected_receipt: Option<Id>,
    state: work::State,
}

/// A session-list cursor is stable across metadata updates and ordinal reuse.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Cursor(bool, u64, u64, Id);

/// Mutations are authorized against a freshly opened and verified catalog.
pub(crate) enum Change {
    Create {
        name: String,
    },
    Rename {
        id: Id,
        expected_name: Option<String>,
        name: String,
    },
    Tab(TabChange),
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
        // A cleanup error preserves the verified catalog and can be retried on next attach.
        let _ = maintenance::sweep(&options, instance);
        drop(guard);
        Ok(Self {
            options,
            lock,
            instance,
            lease,
            uncertain: None,
            published_tab: None,
            obsolete_object: None,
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
            change => Update {
                session: Some(prepare_session(&path, generation, change)?),
                tab: None,
            },
        };
        let obsolete = if let Some(id) = update.tab.as_ref().and_then(|tab| tab.replaces) {
            maintenance::object_for(&path, id)?.filter(|object| {
                update
                    .tab
                    .as_ref()
                    .and_then(|tab| tab.replacement.as_ref())
                    .and_then(maintenance::object_of)
                    != Some(*object)
            })
        } else {
            None
        };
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
            Ok(Record::Session(old)) => Some(Ok(Record::Session(
                update
                    .session
                    .as_ref()
                    .filter(|session| session.replaces == Some(old.id))
                    .map_or(old, |session| session.session.clone()),
            ))),
            Ok(Record::Tab(old))
                if update
                    .tab
                    .as_ref()
                    .is_some_and(|tab| tab.replaces == Some(old.id)) =>
            {
                update
                    .tab
                    .as_ref()
                    .and_then(|tab| tab.replacement.clone())
                    .map(|tab| Ok(Record::Tab(tab)))
            }
            row => Some(row),
        });
        let created = update
            .session
            .as_ref()
            .filter(|session| session.replaces.is_none())
            .map(|session| Ok(Record::Session(session.session.clone())));
        let added_tab = update
            .tab
            .as_ref()
            .filter(|tab| tab.replaces.is_none())
            .and_then(|tab| tab.replacement.clone())
            .map(|tab| Ok(Record::Tab(tab)));
        let rows = rows
            .chain(created)
            .chain(added_tab)
            .chain([Ok(Record::Receipt(receipt))]);
        let outcome = publish(&self.options, generation, rows)?;
        self.published_tab = update
            .tab
            .and_then(|update| update.replacement)
            .map(|tab| (request, tab));
        self.obsolete_object = obsolete;
        match outcome {
            Publication::Confirmed => {
                if let Some(object) = self.obsolete_object.take() {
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
        if let Some(object) = self.obsolete_object.take() {
            let _ = maintenance::reclaim(&self.options, &path, object);
        }
        Ok(receipt.generation)
    }

    /// Take the exact row built by this publication, even if a peer has already advanced it.
    pub(crate) fn published_tab(&self, request: Id) -> io::Result<Tab> {
        self.published_tab
            .as_ref()
            .filter(|(published, _)| *published == request)
            .map(|(_, tab)| tab.clone())
            .ok_or_else(|| invalid("Missing acknowledged tab publication"))
    }

    fn verify(&self, path: &Path) -> io::Result<u64> {
        let generation = audit::validate(path)?;
        synchronize(&self.options)?;
        Ok(generation)
    }

    fn path(&self) -> PathBuf {
        self.options.root.join("catalog")
    }
}

impl Drop for Registry {
    fn drop(&mut self) {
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

struct Update {
    session: Option<SessionUpdate>,
    tab: Option<TabUpdate>,
}

struct TabUpdate {
    replaces: Option<Id>,
    replacement: Option<Tab>,
}

fn prepare_session(path: &Path, generation: u64, change: Change) -> io::Result<SessionUpdate> {
    let (target, expected, name) = match change {
        Change::Create { name } => (None, None, name),
        Change::Rename {
            id,
            expected_name,
            name,
        } => (Some(id), expected_name, name),
        Change::Tab(_) => unreachable!("tab mutations have their own preparation"),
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
    for row in Reader::open(path)? {
        let Record::Session(session) = row? else {
            continue;
        };
        highest = highest.max(session.ordinal);
        if target == Some(session.id) {
            previous = Some(session);
        } else if let (Some(proposed), Some(existing)) = (&name, session.name)
            && UniCase::new(proposed.as_str()) == UniCase::new(existing.as_str())
        {
            return Err(invalid("That session name is in use"));
        }
    }
    let session = if target.is_some() {
        let previous = previous.ok_or_else(|| invalid("Session no longer exists"))?;
        if previous.ordinal == 0 {
            return Err(invalid("The default session cannot be renamed"));
        }
        if previous.name != expected {
            return Err(invalid("Session was renamed by another instance"));
        }
        Session { name, ..previous }
    } else {
        let ordinal = highest
            .checked_add(1)
            .ok_or_else(|| invalid("Session ordinal overflow"))?;
        let id = fresh_session_id(path)?;
        Session {
            id,
            ordinal,
            created: generation,
            name,
            membership: generation,
            focus: None,
        }
    };
    Ok(SessionUpdate {
        session,
        replaces: target,
    })
}

fn fresh_session_id(path: &Path) -> io::Result<Id> {
    loop {
        let candidate = Id::fresh()?;
        let mut collision = false;
        for row in Reader::open(path)? {
            collision = match row? {
                Record::Session(session) => session.id == candidate,
                Record::Tab(tab) => tab.id == candidate,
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
