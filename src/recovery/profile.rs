//! Bounded profile registry worker with independent scratch object preparation.

use super::catalog::{Tab, backup::List, registry::TabChange};
use super::{
    Id, Options,
    catalog::registry::{Change, ChangeStatus, DeadStream, FileBatch, ObjectWriter, Registry},
};
use crate::ssh::address::Server;
use std::{
    collections::HashSet,
    io,
    path::PathBuf,
    sync::{
        Arc,
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
};

type Operation = Box<dyn FnOnce(&mut Registry) + Send>;

/// Only this worker holds the mutable registry and its instance lease.
pub(crate) struct Profile {
    inbox: Option<SyncSender<Operation>>,
    worker: Option<JoinHandle<()>>,
    pub(crate) objects: ObjectWriter,
    pub(crate) instance: Id,
    /// The Instance's folder for working files. It exists until
    /// [`Self::shutdown`] removes it with everything in it.
    pub(crate) work: PathBuf,
    /// The list of the unsaved edits in these that are backed up.
    pub(crate) backup: Arc<List>,
}

impl Profile {
    /// Open the profile on the editor coordinator before transferring it to the profile worker.
    pub(crate) fn new(options: Options) -> io::Result<Self> {
        let mut registry = Registry::open(options)?;
        let objects = registry.writer();
        let instance = registry.instance();
        let work = registry.work();
        let backup = registry.backup().clone();
        let (inbox, jobs) = mpsc::sync_channel::<Operation>(2);
        let worker = thread::Builder::new()
            .name("ede-profile".into())
            .spawn(move || {
                for job in jobs {
                    job(&mut registry);
                }
                #[cfg(test)]
                if registry.seems_dead {
                    registry.kill();
                }
            })?;
        Ok(Self {
            inbox: Some(inbox),
            worker: Some(worker),
            objects,
            instance,
            work,
            backup,
        })
    }

    /// Enqueue bounded metadata work without waiting for the profile lock.
    pub(crate) fn submit<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Registry) -> io::Result<T> + Send + 'static,
    ) -> io::Result<Receiver<io::Result<T>>> {
        let (reply, result) = mpsc::sync_channel(1);
        let operation = Box::new(move |registry: &mut Registry| {
            let result = work(registry);
            let _ = reply.send(result);
        });
        self.inbox
            .as_ref()
            .ok_or_else(closed)?
            .try_send(operation)
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => {
                    io::Error::new(io::ErrorKind::WouldBlock, "Profile worker is busy")
                }
                mpsc::TrySendError::Disconnected(_) => closed(),
            })?;
        Ok(result)
    }

    /// Wait from the coordinator for an ordered action's short metadata acknowledgement.
    pub(crate) fn call<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Registry) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        self.submit(work)?.recv().map_err(|_| closed())?
    }

    /// End as after `kill -9`: nothing is removed, and the others see that nobody
    /// has this Instance any more. The thread ends as well.
    #[cfg(test)]
    pub(crate) fn kill(&mut self) {
        let end = |registry: &mut Registry| {
            registry.seem_dead();
            Ok(())
        };
        self.call(end).unwrap();
        self.inbox = None;
    }

    /// Close the profile and wait until the Instance's folder is removed.
    /// Join after terminal restoration has its own independent cleanup path.
    pub(crate) fn shutdown(mut self) {
        self.inbox.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Publish `change`, and take one that the disk has not confirmed for a failure.
#[cfg(test)]
pub(crate) fn transact(registry: &mut Registry, change: Change) -> io::Result<u64> {
    transact_request(registry, Id::fresh()?, change)
}

#[cfg(test)]
pub(crate) fn transact_tab(registry: &mut Registry, change: TabChange) -> io::Result<Tab> {
    let (tab, unconfirmed) = transact_tab_made(registry, change)?;
    unconfirmed.map_or(Ok(tab), Err)
}

/// As [`transact_made`], with the row that the change built.
pub(crate) fn transact_tab_made(
    registry: &mut Registry,
    change: TabChange,
) -> io::Result<(Tab, Option<io::Error>)> {
    let request = Id::fresh()?;
    let (_, unconfirmed) = transact_made(registry, request, Change::Tab(change))?;
    Ok((registry.published_tab(request)?, unconfirmed))
}

/// Open files as tabs. Returns the rows of those that have one now, and which
/// were refused and why.
pub(crate) fn transact_files(
    registry: &mut Registry,
    batch: FileBatch,
) -> io::Result<(Opened, Option<io::Error>)> {
    let request = Id::fresh()?;
    let (_, unconfirmed) = transact_made(registry, request, Change::Files(batch))?;
    let opened = Opened {
        tabs: registry.published_rows(request)?.to_vec(),
        refused: registry.take_refused_files(request),
    };
    Ok((opened, unconfirmed))
}

/// What became of the files of a [`FileBatch`].
pub(crate) struct Opened {
    pub(crate) tabs: Vec<Tab>,
    pub(crate) refused: Vec<(Id, io::Error)>,
}

/// Publish a new session and return its ID. One that only the disk has not
/// confirmed is made: attaching to it reads the catalog, which confirms it.
pub(crate) fn create_session(
    registry: &mut Registry,
    name: String,
    folder: Option<PathBuf>,
    server: Option<Server>,
) -> io::Result<Id> {
    let change = Change::Create {
        name,
        folder,
        server,
    };
    let (generation, _) = transact_made(registry, Id::fresh()?, change)?;
    registry.created_at(generation)
}

/// Publish `change` as the generation returned, and tell what is wrong when only
/// the disk has not confirmed it. The catalog has it by then: every window reads
/// it, and making it again would find it made. A caller that took it for a
/// failure would go on without what every other window sees.
///
/// The next observation or publication brings it to its end (see [`settle`]).
/// Should the disk not have kept it, the windows follow the catalog back.
pub(crate) fn transact_made(
    registry: &mut Registry,
    request: Id,
    change: Change,
) -> io::Result<(u64, Option<io::Error>)> {
    match transact_request(registry, request, change) {
        Ok(generation) => Ok((generation, None)),
        Err(error) => match registry.unconfirmed(request) {
            Some(generation) => Ok((generation, Some(error))),
            None => Err(error),
        },
    }
}

/// Keep a checkpoint's acknowledgement bound to its original intent.
pub(crate) fn transact_protected_tab(
    registry: &mut Registry,
    request: Id,
    change: TabChange,
) -> io::Result<Tab> {
    let result = transact_request(registry, request, Change::Tab(change));
    if result.is_err() {
        registry.protect_receipt(request);
    }
    result?;
    registry.published_tab(request)
}

/// Retire stale visible streams only after rechecking their lease under
/// publication authority. A remote row with a cached body is adopted by this
/// window instead, which then restores it from the cache.
pub(crate) fn reap_streams(registry: &mut Registry, session: Id) -> io::Result<()> {
    reap_each(
        registry,
        |registry| registry.dead_stream(session),
        |registry, change| transact_made(registry, Id::fresh()?, Change::Tab(change)).map(drop),
    )
}

/// Retire what `next` finds until it finds none.
///
/// A row that another window has just changed answers `NotFound`, and may be
/// named again with its new authority. One that is named again with the same
/// authority is left as it is, or this would never end.
fn reap_each<T>(
    of: &mut T,
    next: impl Fn(&T) -> io::Result<Option<DeadStream>>,
    retire: impl Fn(&mut T, TabChange) -> io::Result<()>,
) -> io::Result<()> {
    let mut tried = HashSet::new();
    while let Some(dead) = next(of)? {
        if !tried.insert(dead.at) {
            break;
        }
        let change = if dead.restorable {
            TabChange::Adopt(dead.at, dead.owner)
        } else {
            TabChange::Reap(dead.at, dead.owner)
        };
        match retire(of, change) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            result => result?,
        }
    }
    Ok(())
}

/// Bring a change that is still open to its end, unless its receipt is
/// protected: then whoever made it asks for it. Returns `false` when the disk
/// did not keep the change, although it was reported as made.
///
/// A file or folder that was renamed has its new name all the same, so that
/// change is made again.
pub(crate) fn settle(registry: &mut Registry) -> io::Result<bool> {
    let mut kept = true;
    if let Some(pending) = registry.pending() {
        if registry.receipt_is_protected(pending) {
            return Ok(true);
        }
        if let Err(error) = registry.resolve(pending) {
            if registry.pending().is_some() {
                return Err(error);
            }
            kept = false;
        }
    }
    if registry.stands_by_rename() {
        kept = registry.repeat_rename()?;
    }
    Ok(kept)
}

/// [`settle`] before something new is done, which has to be tried again when
/// it was planned with a change that is lost.
pub(crate) fn settle_first(registry: &mut Registry) -> io::Result<()> {
    if settle(registry)? {
        return Ok(());
    }
    let lost = "The disk did not keep an earlier change. Try again.";
    Err(io::Error::other(lost))
}

pub(crate) fn transact_request(
    registry: &mut Registry,
    request: Id,
    change: Change,
) -> io::Result<u64> {
    if let Some(pending) = registry.pending() {
        if pending == request {
            return registry.resolve(request);
        }
        if registry.receipt_is_protected(pending) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Awaiting acknowledgement of an earlier session publication",
            ));
        }
    }
    settle_first(registry)?;
    match registry.change(request, change)? {
        ChangeStatus::Committed(generation) => Ok(generation),
        ChangeStatus::Uncertain { request, error } => registry.resolve(request).map_err(|_| error),
    }
}

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "Sessions profile worker stopped")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recovery::catalog::registry::TabAuthority;
    use std::sync::mpsc::sync_channel;

    /// Stage 04, C5: retiring streams goes on with one that another window has
    /// changed meanwhile when it is named with its new authority. It ends when
    /// the same one is refused again and again.
    #[test]
    fn retiring_streams_ends_when_one_is_never_found() {
        let dead = |id: u128, membership| DeadStream {
            at: TabAuthority {
                session: Id(1),
                id: Id(id),
                membership,
            },
            owner: Id(2),
            restorable: false,
        };
        // The streams that are there, by membership, and what was tried.
        let mut peers = (vec![(7, 3), (8, 1), (9, 1)], Vec::new());
        type Peers = (Vec<(u128, u64)>, Vec<(u128, u64)>);
        let next = |peers: &Peers| Ok(peers.0.first().map(|(id, at)| dead(*id, *at)));
        let retire = |peers: &mut Peers, change| {
            let TabChange::Reap(at, _) = change else {
                panic!("it cannot be restored");
            };
            peers.1.push((at.id.0, at.membership));
            match &mut peers.0[0] {
                // It has got another place in the meantime.
                (7, membership @ 3) => *membership = 4,
                (9, _) => {}
                _ => {
                    peers.0.remove(0);
                    return Ok(());
                }
            }
            Err(io::ErrorKind::NotFound.into())
        };
        reap_each(&mut peers, next, retire).unwrap();
        assert_eq!(peers.0, [(9, 1)]);
        assert_eq!(peers.1, [(7, 3), (7, 4), (8, 1), (9, 1)]);
    }

    /// F12: the profile worker queues a bounded number of jobs behind the
    /// running one; more are refused at once as busy rather than blocking
    /// the editor, queued work still completes, and a shut-down worker
    /// reports that it is closed.
    #[test]
    fn a_full_worker_queue_is_refused_as_busy() {
        let directory = tempfile::tempdir().unwrap();
        let profile = Profile::new(Options {
            root: directory.path().join("state"),
            reserve_bytes: 0,
            ..Options::default()
        })
        .unwrap();
        let (started, running) = sync_channel(1);
        let (release, held) = sync_channel::<()>(1);
        let first = profile
            .submit(move |_| {
                started.send(()).unwrap();
                held.recv().unwrap();
                Ok(1)
            })
            .unwrap();
        running.recv().unwrap();
        let queued: Vec<_> = (2..=3)
            .map(|n| profile.submit(move |_| Ok(n)).unwrap())
            .collect();
        let error = profile.submit(|_| Ok(4)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(error.to_string(), "Profile worker is busy");
        release.send(()).unwrap();
        assert_eq!(first.recv().unwrap().unwrap(), 1);
        let results: Vec<_> = queued
            .into_iter()
            .map(|reply| reply.recv().unwrap().unwrap())
            .collect();
        assert_eq!(results, [2, 3]);
        assert_eq!(profile.call(|_| Ok(5)).unwrap(), 5);
        let mut profile = profile;
        profile.inbox.take();
        let error = profile.submit(|_| Ok(6)).unwrap_err();
        assert_eq!(error.to_string(), closed().to_string());
        profile.shutdown();
    }
}
