//! One detached settings operation with a coalesced reload and explicit publication authority.

use super::{Base, Location, Revision, file, ssh};
use crate::ssh::{Ssh, connections::Unread, probe::Refusal};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    thread::{self, JoinHandle},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SaveState {
    Staging,
    Finishing,
    Cancelled,
}

const STAGING: u8 = 0;
const GRANTED: u8 = 1;
const CANCELLED: u8 = 2;

#[derive(Debug, Default)]
struct Grant(AtomicU8);

impl Grant {
    fn grant(&self) -> bool {
        self.0
            .compare_exchange(STAGING, GRANTED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    fn cancel(&self) -> bool {
        self.0
            .compare_exchange(STAGING, CANCELLED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    fn state(&self) -> SaveState {
        match self.0.load(Ordering::Acquire) {
            STAGING => SaveState::Staging,
            GRANTED => SaveState::Finishing,
            _ => SaveState::Cancelled,
        }
    }
}

/// A read or a write that succeeded.
#[derive(Debug)]
struct Done {
    revision: Revision,
    base: Base,
    /// What the user should know although it succeeded.
    note: Option<String>,
}

/// One that did not.
#[derive(Debug)]
struct Failed {
    failure: file::Failure,
    /// Set when `ssh` refused the options, and nothing was written.
    refusal: Option<Refusal>,
}

impl From<file::Failure> for Failed {
    fn from(failure: file::Failure) -> Self {
        Self {
            failure,
            refusal: None,
        }
    }
}

type Reply = Result<Done, Failed>;

fn done((revision, base): (Revision, Base)) -> Done {
    Done {
        revision,
        base,
        note: None,
    }
}

#[derive(Debug)]
enum Operation {
    Read { obsolete: bool },
    Write(Arc<Grant>),
}

#[derive(Debug)]
struct Task {
    operation: Operation,
    worker: JoinHandle<Reply>,
}

/// Outcome reconciled with the Settings draft before accepting another key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Update {
    ReadApplied,
    WriteApplied,
    Diagnostic,
    Cancelled,
}

/// Main-thread revision and settings file scheduling. Dropping never joins I/O.
#[derive(Debug, Default)]
pub(crate) struct Service {
    pub applied: Revision,
    pub base: Option<Base>,
    pub user_config: bool,
    pub diagnostic: Option<String>,
    /// What `ssh` refused in the last save, which [`Self::diagnostic`] says in
    /// words.
    pub refusal: Option<Refusal>,
    /// What the user should know about the last save, which succeeded.
    pub note: Option<String>,
    /// Why [`Self::applied`] has ede's own values and not those of the user. Once they
    /// were read, the last good ones stay.
    pub unread: Option<Unread>,
    pub starting: bool,
    queued_reload: bool,
    task: Option<Task>,
    ready: Option<(Update, Done)>,
}

impl Service {
    /// Scheduling a read performs no filesystem I/O.
    pub fn startup(&mut self, location: &Location) {
        if location.user_directory().is_some() {
            self.starting = true;
            self.reload();
        }
    }

    /// A later read revokes any earlier read and waits for an admitted write.
    pub fn reload(&mut self) {
        self.queued_reload = true;
        if self
            .ready
            .as_ref()
            .is_some_and(|(update, _)| *update == Update::ReadApplied)
        {
            self.ready = None;
        }
        if let Some(Task {
            operation: Operation::Read { obsolete },
            ..
        }) = &mut self.task
        {
            *obsolete = true;
        }
    }

    /// Escape the initial read with defaults and no verified save base.
    pub fn bypass(&mut self) {
        if self.starting {
            self.reload();
            self.queued_reload = false;
            self.starting = false;
            self.unread = Some(Unread::Skipped);
        }
    }

    /// A read or a write has failed.
    fn fail(&mut self, message: String) {
        if self.starting || self.unread.is_some() {
            self.unread = Some(Unread::Error);
        }
        self.starting = false;
        self.diagnostic = Some(message);
    }

    /// Starting a write transfers one immutable draft and its original base.
    ///
    /// `ssh` checks the SSH settings that the draft changes before anything is
    /// written, when there is one to ask.
    pub fn save(
        &mut self,
        location: &Location,
        base: Base,
        draft: Revision,
        ssh: Option<&Ssh>,
    ) -> Result<(), String> {
        let root = location
            .user_directory()
            .ok_or("Settings are read-only in this session")?
            .to_owned();
        if self.base.as_ref() != Some(&base) {
            return Err("The settings base has changed. Reload settings before saving.".into());
        }
        if self.task.is_some() || self.queued_reload || self.ready.is_some() {
            return Err("Busy: a settings operation is still running".into());
        }
        let grant = Arc::new(Grant::default());
        let authority = grant.clone();
        let ssh = ssh.cloned();
        let before = self.applied.ssh_config();
        let write = move || {
            let mut notes = Vec::new();
            if let Some(ssh) = ssh {
                let after = draft.ssh_config();
                let stop = || authority.state() == SaveState::Cancelled;
                notes = ssh
                    .check(&before, &after, &stop)
                    .map_err(|refusal| Failed {
                        failure: file::Failure {
                            message: crate::text::safe(&ssh::describe(&refusal, &after)),
                            uncertain: false,
                        },
                        refusal: Some(refusal),
                    })?;
                if stop() {
                    // Whatever is returned, the caller hears that it was
                    // cancelled.
                    return Err(file::Failure {
                        message: "Settings save cancelled".into(),
                        uncertain: false,
                    }
                    .into());
                }
            }
            let written = file::save(&root, &base, draft, || authority.grant())?;
            let note = (!notes.is_empty()).then(|| crate::text::safe(&notes.join(". ")));
            Ok(Done {
                note,
                ..done(written)
            })
        };
        let worker = spawn(write).map_err(|error| error.to_string())?;
        self.note = None;
        self.task = Some(Task {
            operation: Operation::Write(grant),
            worker,
        });
        Ok(())
    }

    /// Whether a read or write is running, queued, or waiting to be applied:
    /// [`Self::save`] would refuse with "Busy" (or "still loading") now.
    pub fn busy(&self) -> bool {
        self.starting || self.task.is_some() || self.queued_reload || self.ready.is_some()
    }

    /// Show pending writes, including an irreversible publication in progress.
    pub fn save_state(&self) -> Option<SaveState> {
        if self
            .ready
            .as_ref()
            .is_some_and(|(update, _)| *update == Update::WriteApplied)
        {
            return Some(SaveState::Finishing);
        }
        match self.task.as_ref().map(|task| &task.operation) {
            Some(Operation::Write(grant)) => Some(grant.state()),
            _ => None,
        }
    }

    /// Cancel has no authority after the worker acquired the publication grant.
    pub fn cancel_save(&self) -> bool {
        match self.task.as_ref().map(|task| &task.operation) {
            Some(Operation::Write(grant)) => grant.cancel(),
            _ => false,
        }
    }

    /// Poll one completion and then start the latest pending reload.
    pub fn poll(&mut self, location: &Location) -> Option<Update> {
        if self.ready.is_some() {
            return None;
        }
        if let Some(task) = self.task.take_if(|task| task.worker.is_finished()) {
            let result = task.worker.join().unwrap_or_else(|_| {
                Err(file::Failure {
                    message: "Settings worker stopped unexpectedly".into(),
                    uncertain: matches!(&task.operation, Operation::Write(grant) if grant.state() == SaveState::Finishing),
                }.into())
            });
            // Report a definitive completion before admitting a queued reload.
            return self.complete(task.operation, result);
        }
        if self.task.is_none() && self.queued_reload {
            self.queued_reload = false;
            if let Some(root) = location.user_directory().map(PathBuf::from) {
                match spawn(move || Ok(done(file::load(&root)?))) {
                    Ok(worker) => {
                        self.task = Some(Task {
                            operation: Operation::Read { obsolete: false },
                            worker,
                        })
                    }
                    Err(error) => {
                        self.fail(format!("Unable to start settings worker: {error}"));
                        return Some(Update::Diagnostic);
                    }
                }
            }
        }
        None
    }

    fn complete(&mut self, operation: Operation, result: Reply) -> Option<Update> {
        let applied = match operation {
            Operation::Read { obsolete: true } => return None,
            Operation::Read { obsolete: false } => Update::ReadApplied,
            Operation::Write(grant) if grant.state() == SaveState::Cancelled => {
                return Some(Update::Cancelled);
            }
            Operation::Write(_) => Update::WriteApplied,
        };
        match result {
            Ok(done) => {
                self.ready = Some((applied, done));
                None
            }
            Err(Failed { failure, refusal }) => {
                if failure.uncertain {
                    self.base = None;
                }
                self.fail(failure.message);
                self.refusal = refusal;
                Some(Update::Diagnostic)
            }
        }
    }

    /// The terminal owner admits these values, and the Remote policy of the
    /// same revision, ahead of further actions before publishing the map.
    pub fn ready_values(&self) -> Option<(super::Values, crate::remote::Policy)> {
        self.ready
            .as_ref()
            .map(|(_, done)| (done.revision.values, done.revision.remote_policy()))
    }

    /// Make a successful and ordered revision visible in the terminal owner.
    pub fn apply_ready(&mut self) -> Option<Update> {
        let (update, done) = self.ready.take()?;
        self.starting = false;
        self.unread = None;
        self.applied = done.revision;
        self.user_config = done.base.present();
        self.base = Some(done.base);
        self.diagnostic = None;
        self.refusal = None;
        self.note = done.note;
        Some(update)
    }

    /// The user changed what `ssh` refused. The next save asks again.
    pub fn forget_refusal(&mut self) {
        if self.refusal.take().is_some() {
            self.diagnostic = None;
        }
    }

    /// Serialize exit with publication. A stalled worker is always left detached.
    pub fn exit(&mut self, location: &Location) -> Option<String> {
        self.queued_reload = false;
        let writing = self
            .save_state()
            .is_some_and(|state| state != SaveState::Cancelled);
        let report = self.poll(location).or_else(|| self.apply_ready());
        self.cancel_save();
        match report {
            Some(Update::WriteApplied) => Some("Settings saved".into()),
            Some(Update::Diagnostic) if writing => self.diagnostic.clone(),
            _ => None,
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.cancel_save();
    }
}

#[cfg(test)]
thread_local! {
    /// Make the next `spawn` on this thread fail, as when the process is out
    /// of threads; a test seam, since that state cannot be produced safely.
    static REFUSE_SPAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn spawn(task: impl FnOnce() -> Reply + Send + 'static) -> std::io::Result<JoinHandle<Reply>> {
    #[cfg(test)]
    if REFUSE_SPAWN.replace(false) {
        return Err(std::io::Error::other("thread limit reached"));
    }
    thread::Builder::new()
        .name("ede-settings".into())
        .spawn(task)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Scalar;
    use std::{fs, sync::mpsc, time::Instant};

    fn fixture() -> (tempfile::TempDir, Location) {
        let root = tempfile::tempdir().unwrap();
        let location = Location {
            directory: Some(root.path().to_owned()),
            safe: false,
        };
        (root, location)
    }

    fn wait_finished(service: &Service) {
        let deadline = crate::test_support::deadline();
        while !service.task.as_ref().unwrap().worker.is_finished() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
    }

    #[test]
    fn bypass_and_superseded_reads_cannot_publish_values_or_diagnostics() {
        for stale_success in [true, false] {
            let (root, location) = fixture();
            let mut service = Service::default();
            let mut old = Revision::default();
            old.values.set(Scalar::Checkpoint, Some(22));
            let (release, held) = mpsc::sync_channel(0);
            service.starting = true;
            service.task = Some(Task {
                operation: Operation::Read { obsolete: false },
                worker: spawn(move || {
                    held.recv_timeout(crate::test_support::timeout()).unwrap();
                    if stale_success {
                        Ok(done((old, Base::Missing)))
                    } else {
                        Err(file::Failure {
                            message: "obsolete error".into(),
                            uncertain: false,
                        }
                        .into())
                    }
                })
                .unwrap(),
            });

            service.bypass();
            fs::write(
                root.path().join("config.toml"),
                "[recovery]\ncheckpoint_interval_seconds = 7",
            )
            .unwrap();
            service.reload();
            release.send(()).unwrap();
            wait_finished(&service);
            assert_eq!(service.poll(&location), None);
            assert!(
                service.ready_values().is_none(),
                "revoked initial read offered a revision"
            );
            assert!(
                service.diagnostic.is_none(),
                "revoked initial read published a diagnostic"
            );
            assert!(service.base.is_none());
            assert_eq!(service.applied.values.get(Scalar::Checkpoint), 5);

            assert_eq!(service.poll(&location), None);
            wait_finished(&service);
            service.poll(&location);
            assert_eq!(
                service.applied.values.get(Scalar::Checkpoint),
                5,
                "before editor admission"
            );
            assert_eq!(service.ready_values().unwrap().0.get(Scalar::Checkpoint), 7);
            assert_eq!(service.apply_ready(), Some(Update::ReadApplied));
            assert_eq!(service.applied.values.get(Scalar::Checkpoint), 7);
            assert!(service.user_config);
        }
    }

    /// ede goes on with its own values when the first read fails or the user does not
    /// wait for it, and that is known until the file could be read. After that the last
    /// good values stay.
    #[test]
    fn values_that_were_never_read_are_known_as_such() {
        let (root, location) = fixture();
        let file = root.path().join("config.toml");
        let good = "[recovery]\ncheckpoint_interval_seconds = 7";
        let settle = |service: &mut Service| {
            assert_eq!(service.poll(&location), None);
            wait_finished(service);
            let update = service.poll(&location);
            update.or_else(|| service.apply_ready())
        };
        for skips in [false, true] {
            let mut service = Service::default();
            fs::write(&file, "tab_width = = 4").unwrap();
            service.startup(&location);
            assert_eq!(service.unread, None);
            if skips {
                service.bypass();
                assert_eq!(service.unread, Some(Unread::Skipped));
                service.reload();
            }
            assert_eq!(settle(&mut service), Some(Update::Diagnostic));
            assert_eq!(service.unread, Some(Unread::Error));

            fs::write(&file, good).unwrap();
            service.reload();
            assert_eq!(settle(&mut service), Some(Update::ReadApplied));
            assert_eq!(service.unread, None);
            fs::write(&file, "tab_width = = 4").unwrap();
            service.reload();
            assert_eq!(settle(&mut service), Some(Update::Diagnostic));
            assert_eq!(service.unread, None);
            assert_eq!(service.applied.values.get(Scalar::Checkpoint), 7);
        }
        // Out of threads.
        let mut service = Service::default();
        service.startup(&location);
        REFUSE_SPAWN.set(true);
        assert_eq!(service.poll(&location), Some(Update::Diagnostic));
        assert_eq!(service.unread, Some(Unread::Error));
    }

    #[test]
    fn explicit_reload_waits_for_write_and_reports_both_revisions_in_order() {
        let (root, location) = fixture();
        let mut service = Service::default();
        let mut candidate = Revision::default();
        candidate.values.set(Scalar::Checkpoint, Some(13));
        let path = root.path().to_owned();
        let (release, held) = mpsc::sync_channel(0);
        let grant = Arc::new(Grant::default());
        let permit = grant.clone();
        service.task = Some(Task {
            operation: Operation::Write(grant),
            worker: spawn(move || {
                let written = file::save(&path, &Base::Missing, candidate, || {
                    held.recv_timeout(crate::test_support::timeout()).unwrap();
                    permit.grant()
                })?;
                Ok(done(written))
            })
            .unwrap(),
        });
        service.reload();
        assert_eq!(service.poll(&location), None);
        assert_eq!(service.save_state(), Some(SaveState::Staging));
        release.send(()).unwrap();
        wait_finished(&service);
        assert_eq!(service.poll(&location), None);
        assert_eq!(service.apply_ready(), Some(Update::WriteApplied));
        assert_eq!(service.applied.values.get(Scalar::Checkpoint), 13);
        assert_eq!(service.poll(&location), None);
        wait_finished(&service);
        service.poll(&location);
        assert_eq!(service.apply_ready(), Some(Update::ReadApplied));
        assert_eq!(service.applied.values.get(Scalar::Checkpoint), 13);
    }

    #[test]
    fn save_cancel_or_shutdown_serializes_against_publication_grant() {
        for granted_first in [false, true] {
            for shutdown in [false, true] {
                let (root, location) = fixture();
                let mut service = Service::default();
                let grant = Arc::new(Grant::default());
                let authority = grant.clone();
                let path = root.path().to_owned();
                let (staged, at_grant) = mpsc::sync_channel(0);
                let (release, held) = mpsc::sync_channel(0);
                service.task = Some(Task {
                    operation: Operation::Write(grant),
                    worker: spawn(move || {
                        let written =
                            file::save(&path, &Base::Missing, Revision::default(), || {
                                let authorized = granted_first && authority.grant();
                                staged.send(()).unwrap();
                                held.recv_timeout(crate::test_support::timeout()).unwrap();
                                if granted_first {
                                    authorized
                                } else {
                                    authority.grant()
                                }
                            })?;
                        Ok(done(written))
                    })
                    .unwrap(),
                });
                at_grant
                    .recv_timeout(crate::test_support::timeout())
                    .unwrap();
                if shutdown {
                    assert!(
                        service.exit(&location).is_none(),
                        "exit must leave a held worker detached"
                    );
                } else {
                    assert_eq!(service.cancel_save(), !granted_first);
                }
                assert_eq!(
                    service.save_state(),
                    Some(if granted_first {
                        SaveState::Finishing
                    } else {
                        SaveState::Cancelled
                    })
                );
                release.send(()).unwrap();
                wait_finished(&service);
                assert_eq!(
                    root.path().join("config.toml").exists(),
                    granted_first,
                    "publication violated grant ordering"
                );
                if shutdown {
                    assert_eq!(
                        service.exit(&location).as_deref(),
                        granted_first.then_some("Settings saved")
                    );
                } else {
                    assert_eq!(
                        service.poll(&location),
                        (!granted_first).then_some(Update::Cancelled)
                    );
                    assert_eq!(
                        service.apply_ready(),
                        granted_first.then_some(Update::WriteApplied)
                    );
                }
            }
        }
    }

    /// A write worker that panics after taking the publication grant leaves
    /// the file state unknown: the base is revoked. One that panics before
    /// the grant published nothing, so the base stays.
    /// C7: a save that waits for `ssh` can be cancelled. Nothing is written,
    /// and the `ssh` that did not answer is ended.
    #[test]
    fn a_save_is_cancelled_while_ssh_is_asked() {
        let (root, location) = fixture();
        let slow = crate::ssh::tests::Fixture::script(
            "OpenSSH_9.6p1",
            "echo $$ > \"$0.pid\"; exec sleep 60\n",
        );
        let mut service = Service::default();
        service.base = Some(Base::Missing);
        let mut draft = Revision::default();
        draft.values.set(Scalar::DropSilent, Some(20));
        service
            .save(&location, Base::Missing, draft, Some(&slow.ssh()))
            .unwrap();
        let started = slow.home.with_file_name("ssh.pid");
        let deadline = crate::test_support::deadline();
        let pid = loop {
            if let Ok(pid) = fs::read_to_string(&started)
                && let Ok(pid) = pid.trim().parse()
            {
                break nix::unistd::Pid::from_raw(pid);
            }
            assert!(Instant::now() < deadline);
            thread::sleep(std::time::Duration::from_millis(1));
        };
        assert_eq!(service.save_state(), Some(SaveState::Staging));
        assert!(service.cancel_save());
        // Well before the 5 seconds that `ssh` is given.
        let cancelled = Instant::now();
        wait_finished(&service);
        assert!(cancelled.elapsed() < std::time::Duration::from_secs(4));
        assert_eq!(service.poll(&location), Some(Update::Cancelled));
        assert!(!root.path().join("config.toml").exists());
        assert!(nix::sys::signal::kill(pid, None).is_err());
        assert_eq!(service.applied.values.get(Scalar::DropSilent), 45);
    }

    #[test]
    fn a_writer_panic_is_uncertain_only_after_the_grant() {
        for granted in [false, true] {
            let (_root, location) = fixture();
            let mut service = Service::default();
            service.base = Some(Base::Missing);
            let grant = Arc::new(Grant::default());
            let authority = grant.clone();
            service.task = Some(Task {
                operation: Operation::Write(grant),
                worker: spawn(move || {
                    if granted {
                        assert!(authority.grant());
                    }
                    panic!("writer stopped");
                })
                .unwrap(),
            });
            wait_finished(&service);
            assert_eq!(service.poll(&location), Some(Update::Diagnostic));
            assert_eq!(
                service.diagnostic.as_deref(),
                Some("Settings worker stopped unexpectedly")
            );
            assert_eq!(service.base.is_none(), granted);
        }
    }

    /// A reload that cannot start a thread ends startup with a diagnostic
    /// and leaves nothing queued; a write that cannot start is refused.
    #[test]
    fn workers_that_cannot_start_are_reported() {
        let (_root, location) = fixture();
        let mut service = Service::default();
        service.startup(&location);
        REFUSE_SPAWN.set(true);
        assert_eq!(service.poll(&location), Some(Update::Diagnostic));
        assert_eq!(
            service.diagnostic.as_deref(),
            Some("Unable to start settings worker: thread limit reached")
        );
        assert!(!service.starting);
        assert!(service.task.is_none());
        assert_eq!(service.poll(&location), None, "nothing stays queued");

        service.base = Some(Base::Missing);
        REFUSE_SPAWN.set(true);
        assert_eq!(
            service.save(&location, Base::Missing, Revision::default(), None),
            Err("thread limit reached".into())
        );
        assert_eq!(service.save_state(), None);
    }

    /// Safe mode, a changed base and a running operation each refuse a save
    /// before any worker starts.
    #[test]
    fn saves_are_refused_in_safe_mode_on_a_changed_base_or_while_busy() {
        let (root, location) = fixture();
        let safe = Location {
            directory: Some(root.path().to_owned()),
            safe: true,
        };
        let mut service = Service::default();
        service.base = Some(Base::Missing);
        assert_eq!(
            service.save(&safe, Base::Missing, Revision::default(), None),
            Err("Settings are read-only in this session".into())
        );
        fs::write(root.path().join("config.toml"), "# present\n").unwrap();
        let (_, present) = file::load(root.path()).unwrap();
        assert!(
            service
                .save(&location, present.clone(), Revision::default(), None)
                .unwrap_err()
                .contains("base has changed")
        );
        service.reload();
        assert!(
            service
                .save(&location, Base::Missing, Revision::default(), None)
                .unwrap_err()
                .starts_with("Busy")
        );
        assert!(service.task.is_none(), "no refused save started a worker");
        assert_eq!(
            fs::read_to_string(root.path().join("config.toml")).unwrap(),
            "# present\n"
        );
    }

    /// Exit reports a write that failed, but not a failed read.
    #[test]
    fn exit_reports_a_failed_write_but_not_a_failed_read() {
        for write in [true, false] {
            let (_root, location) = fixture();
            let mut service = Service::default();
            let grant = Arc::new(Grant::default());
            let authority = grant.clone();
            service.task = Some(Task {
                operation: if write {
                    Operation::Write(grant)
                } else {
                    Operation::Read { obsolete: false }
                },
                worker: spawn(move || {
                    assert!(authority.grant());
                    Err(file::Failure {
                        message: "Settings file was not saved: disk full".into(),
                        uncertain: false,
                    }
                    .into())
                })
                .unwrap(),
            });
            wait_finished(&service);
            assert_eq!(
                service.exit(&location).as_deref(),
                write.then_some("Settings file was not saved: disk full")
            );
        }
    }

    #[test]
    fn uncertain_publication_keeps_old_values_and_revokes_the_save_base() {
        let (_root, location) = fixture();
        let mut service = Service::default();
        service.applied.values.set(Scalar::Checkpoint, Some(3));
        service.user_config = true;
        service.base = Some(Base::Missing);
        let grant = Arc::new(Grant::default());
        assert!(grant.grant());
        assert_eq!(
            service.complete(
                Operation::Write(grant),
                Err(file::Failure {
                    uncertain: true,
                    message: "reload required".into(),
                }
                .into())
            ),
            Some(Update::Diagnostic)
        );
        assert_eq!(service.applied.values.get(Scalar::Checkpoint), 3);
        assert!(service.user_config);
        assert!(service.base.is_none());
        assert!(
            service
                .save(&location, Base::Missing, Revision::default(), None)
                .unwrap_err()
                .contains("Reload")
        );
    }
}
