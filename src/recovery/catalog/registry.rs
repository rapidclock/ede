//! Serialized profile membership transactions and acknowledgement recovery.

use super::{
    Id, Options, Publication, Reader, Receipt, Record, Session, audit, invalid, lock_file,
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

/// One registration per worker. The lease protects the receipt while the instance lives.
pub(super) struct Registry {
    options: Options,
    lock: File,
    instance: Id,
    lease: File,
    uncertain: Option<Id>,
}

/// A session-list cursor is stable across metadata updates and ordinal reuse.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Cursor(bool, u64, u64, Id);

/// Mutations are authorized against a freshly opened and verified catalog.
pub(super) enum Change {
    Create {
        name: String,
    },
    Rename {
        id: Id,
        expected_name: Option<String>,
        name: String,
    },
}

/// A post-rename failure keeps the original request and its local work alive.
#[derive(Debug)]
pub(super) enum ChangeStatus {
    Committed(u64),
    Uncertain { request: Id, error: io::Error },
}

impl Registry {
    pub(super) fn open(options: Options) -> io::Result<Self> {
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
        drop(guard);
        Ok(Self {
            options,
            lock,
            instance,
            lease,
            uncertain: None,
        })
    }

    /// List a bounded page in creation order, with default first.
    pub(super) fn page(&self, after: Option<Cursor>) -> io::Result<Vec<Session>> {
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
    pub(super) fn change(&mut self, request: Id, change: Change) -> io::Result<ChangeStatus> {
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
            return Ok(ChangeStatus::Committed(receipt.generation));
        }
        if self.uncertain.is_some() {
            return Ok(ChangeStatus::Uncertain {
                request,
                error: io::Error::other("Session publication receipt is missing"),
            });
        }
        let generation = next_generation(generation)?;
        let update = prepare_session(&path, generation, change)?;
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
            Ok(Record::Session(old)) if update.replaces == Some(old.id) => {
                Some(Ok(Record::Session(update.session.clone())))
            }
            row => Some(row),
        });
        let created = update
            .replaces
            .is_none()
            .then(|| Ok(Record::Session(update.session.clone())));
        let rows = rows.chain(created).chain([Ok(Record::Receipt(receipt))]);
        match publish(&self.options, generation, rows)? {
            Publication::Confirmed => Ok(ChangeStatus::Committed(generation)),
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
        unlock(&self.lease);
    }
}

impl Session {
    pub(super) fn cursor(&self) -> Cursor {
        Cursor(self.ordinal != 0, self.created, self.ordinal, self.id)
    }

    pub(super) fn label(&self) -> String {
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

fn prepare_session(path: &Path, generation: u64, change: Change) -> io::Result<SessionUpdate> {
    let (target, expected, name) = match change {
        Change::Create { name } => (None, None, name),
        Change::Rename {
            id,
            expected_name,
            name,
        } => (Some(id), expected_name, name),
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
    let lease = private_open(&directory.join("lease"), false)?;
    if try_lock(&lease)? {
        unlock(&lease);
        Ok(false)
    } else {
        Ok(true)
    }
}
