//! Streamed guarded save: pre-commit failures preserve the old name; post-commit
//! failures report uncertainty and never attempt a blind rollback.

use super::{
    Cancellation, DocumentId, Error, IoPoint, Revision,
    history::State,
    kept::Mark,
    model::{Baseline, Document, Place},
    platform::{self, Version},
    server::{Look, ServerSave},
    snapshot::Snapshot,
    source::Reader,
};
use crate::ssh::files::Files;
use std::{
    convert::Infallible,
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::Duration,
};

/// Explicit destination intent; no unconditional force-overwrite operation exists.
#[derive(Debug)]
pub enum SaveTarget {
    /// Replace the acknowledged destination only if its complete baseline still matches.
    Current,
    /// Replace the version of a server's file that the user was last warned
    /// about, and no other. The number is that of the warning. Only a document
    /// with kept edits to a file that has changed since has one.
    Overwrite(u64),
    /// Create a path atomically, failing if another writer already created it.
    New(PathBuf),
}
/// Name-publication outcome, distinct from the revision being serialized.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SaveOutcome {
    /// Complete output and parent-directory synchronization acknowledged.
    Saved,
    /// This operation did not publish a destination name. When it is the next try of
    /// one that had no answer to its last step, the file does not have the text of that
    /// one either, or the path leads to another file by now.
    NotCommitted,
    /// The destination name was published, but a subsequent check/sync failed. Or an
    /// earlier try can have done that, and nobody could look yet.
    CommittedDurabilityUncertain,
}
/// How often a server may stop answering during one save. Something on it can hang
/// whenever this file is touched, and every try ends the connection for all others.
pub(crate) const UNANSWERED: u32 = 2;
/// What an earlier try of the same save can have left on the server.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Earlier {
    /// Nothing: there was none, or its text is known not to be there.
    #[default]
    Nothing,
    /// It had no answer to its last step, so that the text can be there. When it is
    /// not, this one saves it.
    Unanswered,
    /// The same, and this one only looks.
    OnlyLook,
}
impl Earlier {
    /// `was_cut` when the last try had no answer to its last step, or could not look
    /// what became of that. `unanswered` is how often the server stopped answering.
    pub(crate) fn of(was_cut: bool, unanswered: u32) -> Self {
        match was_cut {
            false => Self::Nothing,
            true if unanswered < UNANSWERED => Self::Unanswered,
            true => Self::OnlyLook,
        }
    }

    pub(super) fn is_open(self) -> bool {
        self != Self::Nothing
    }
}
/// Exact save outcome, including an OS/semantic error when acknowledgement failed.
#[derive(Debug)]
pub struct SaveReport {
    /// Originating document; late UI completion must not revive a closed document.
    pub document: DocumentId,
    /// Immutable revision serialized, which may precede the document's current revision.
    pub revision: Revision,
    /// Whether the destination name was changed.
    pub outcome: SaveOutcome,
    /// Failure detail; present for either unsuccessful acknowledgement outcome.
    pub error: Option<Error>,
}
impl Document {
    /// Serialize exactly the supplied snapshot. Blocking; execute on a storage worker.
    ///
    /// A successful save retains undo and only marks that content state clean. A
    /// save of an older state leaves newer edits dirty. Cancellation is honored
    /// before name publication, then completion reports the actual commit outcome.
    pub fn save(
        &mut self,
        snapshot: &Snapshot,
        target: SaveTarget,
        cancel: &Cancellation,
    ) -> SaveReport {
        match self.prepare_save(snapshot, target) {
            Ok(task) => self.finish_save(task.run(cancel, None)),
            Err(error) => SaveReport {
                document: self.id(),
                revision: snapshot.revision(),
                outcome: SaveOutcome::NotCommitted,
                error: Some(error),
            },
        }
    }
    /// Capture the destination baseline without holding the mutation lock during I/O.
    pub(super) fn prepare_save(
        &mut self,
        snapshot: &Snapshot,
        target: SaveTarget,
    ) -> Result<SaveTask, Error> {
        if snapshot.document() != self.id() || !snapshot.is_of(&self.store) {
            return Err(Error::Closed);
        }
        let store = self.store.lock().map_err(|_| Error::CorruptStorage)?;
        let task = SaveTask {
            document: self.id(),
            revision: snapshot.revision(),
            state: *snapshot.state,
            folder: store.directory.path().parent().map(Path::to_owned),
            reader: store.reader()?,
            baseline: self.baseline.clone(),
            target,
            excluded: [None, None],
            files: None,
            earlier: Earlier::Nothing,
            mark: self.mark.clone(),
            backup: None,
            is_noted: false,
        };
        if task.is_to_own_file() {
            self.kept.writing = Some((task.revision, task.state));
        }
        Ok(task)
    }
    /// The same for a Save As, which is not only a copy: when ede is killed after it,
    /// the tab can have the new file already. A save of which nobody knows what became
    /// of it goes before, unless this is the next try of that one.
    pub(super) fn note_save_as(&mut self, mut task: SaveTask) -> SaveTask {
        let text = Some((task.revision, task.state));
        let writing = self.kept.writing;
        let is_next_try = task.earlier.is_open() && writing == text;
        if !task.is_to_own_file() && (writing.is_none() || is_next_try) {
            self.kept.writing = text;
            task.is_noted = true;
        }
        task
    }
    /// Reconcile precisely the state published by a save, preserving newer edits.
    pub(super) fn finish_save(&mut self, completion: SaveCompletion) -> SaveReport {
        let is_open = completion.report.outcome == SaveOutcome::CommittedDurabilityUncertain;
        if completion.is_noted && !is_open {
            self.kept.writing = None;
        }
        if let Some(found) = completion.found {
            self.locate_for_save(found);
        }
        match completion.baseline {
            Some(baseline) => {
                self.baseline = Some(baseline);
                self.kept.writing = None;
                let saved = completion.report.revision;
                let waiting = &mut self.kept.waiting;
                let kept = waiting.iter().position(|(kept, _)| *kept == saved);
                kept.map(|at| waiting.remove(at));
                self.attention = false;
                self.mark = None;
            }
            None if is_open => self.attention = true,
            // The try before did not do it either, so that nothing is uncertain.
            None if completion.is_next_try
                || matches!(completion.report.error, Some(Error::ChangedMeanwhile(_))) =>
            {
                self.attention = false;
            }
            None => {}
        }
        if let Some(mark) = completion.mark
            && self.is_marked()
        {
            self.mark = Some(mark);
        }
        completion.report
    }
    /// The save has found the file, after a rename in its path had left open where
    /// that is. The next try of the save then knows the place. The path can have
    /// changed once more since.
    fn locate_for_save(&mut self, found: FoundAt) {
        let Some(baseline) = &mut self.baseline else {
            return;
        };
        if baseline.supplied.as_os_str() != found.supplied.as_os_str() {
            return;
        }
        if !found.is_warned {
            baseline.locate(found.resolved);
        } else if let Some(mark) = &mut self.mark {
            mark.locate(found.resolved);
        }
    }
}

impl Snapshot {
    /// Publish the retained bytes to a new path without acquiring a saved baseline.
    /// `files` are those of the server where the path is, if it is on one, or
    /// why they are not at hand.
    pub(crate) fn export_retained(
        &self,
        path: PathBuf,
        sources: [Option<&Path>; 2],
        files: Result<Option<Files>, Error>,
        earlier: Earlier,
        cancel: &Cancellation,
    ) -> SaveReport {
        let result = (|| {
            Ok(SaveTask {
                document: self.document(),
                revision: self.revision(),
                state: *self.state,
                reader: super::source::Reader {
                    source: self.reader.source.reader()?,
                    tree: self.reader.tree.reader()?,
                },
                folder: None,
                baseline: None,
                target: SaveTarget::New(path),
                excluded: sources.map(|source| source.map(Path::to_owned)),
                files: files?,
                earlier,
                mark: None,
                backup: None,
                is_noted: false,
            })
        })();
        match result {
            Ok(task) => task.run(cancel, None).report,
            Err(error) => SaveReport {
                document: self.document(),
                revision: self.revision(),
                outcome: if earlier.is_open() {
                    SaveOutcome::CommittedDurabilityUncertain
                } else {
                    SaveOutcome::NotCommitted
                },
                error: Some(error),
            },
        }
    }

    /// The same on a server. `connect` waits for the files of a connection to it. When
    /// that ends meanwhile, this begins again with the next one, with the end of a save
    /// for a server that stops answering.
    pub(crate) fn export_to_server(
        &self,
        path: &Path,
        sources: [Option<&Path>; 2],
        mut connect: impl FnMut() -> Result<Files, Error>,
        cancel: &Cancellation,
    ) -> SaveReport {
        let (mut was_cut, mut unanswered) = (false, 0);
        loop {
            let files = connect();
            let there = files.as_ref().ok().cloned();
            let mut report = self.export_retained(
                path.to_owned(),
                sources,
                files.map(Some),
                Earlier::of(was_cut, unanswered),
                cancel,
            );
            let is_cut = matches!(report.error, Some(Error::Disconnected));
            let has_only_looked = matches!(report.error, Some(Error::DidNotArrive));
            let Some(there) = there.filter(|_| is_cut || has_only_looked) else {
                return report;
            };
            was_cut = report.outcome == SaveOutcome::CommittedDurabilityUncertain;
            unanswered += u32::from(is_cut && there.fell_silent());
            if !was_cut && unanswered >= UNANSWERED {
                let text = format!("{} stopped answering twice", there.server());
                report.error = Some(Error::Server(text));
                return report;
            }
        }
    }
}
/// Independent immutable save input; its caller must retain the snapshot lease until reconciliation.
pub(super) struct SaveTask {
    document: DocumentId,
    revision: Revision,
    state: State,
    reader: Reader,
    /// Where the working files of all documents are.
    folder: Option<PathBuf>,
    baseline: Option<Baseline>,
    target: SaveTarget,
    excluded: [Option<PathBuf>; 2],
    /// The files of the server where the target is. `None` for a target on
    /// this computer.
    files: Option<Files>,
    earlier: Earlier,
    /// That the document has kept edits to a file that has changed since.
    mark: Option<Box<Mark>>,
    backup: Option<UntilBackup>,
    /// The document has noted that this Save As writes its text.
    is_noted: bool,
}
/// What a save finds out on its way.
#[derive(Default)]
pub(super) struct Learned {
    /// The file with the user's name can be the new one.
    pub(super) committed: bool,
    /// What the user is warned about from now on, when the file was looked at for
    /// that.
    pub(super) warned: Option<Box<Mark>>,
    /// Where the file is that a save was to replace, when a rename had left that open.
    pub(super) place: Option<PathBuf>,
}
/// A file whose place a save has found out.
struct FoundAt {
    /// The path that led there.
    supplied: PathBuf,
    resolved: PathBuf,
    /// It is the one that the user was warned about.
    is_warned: bool,
}
/// Is over, by the other end being dropped, when the text of a save is backed up or
/// that has failed.
///
/// The save puts nothing in the place of the file before. So after a crash at any
/// moment ede knows its own text when it finds that in the file.
pub(crate) type UntilBackup = Receiver<Infallible>;

/// Wait for the end of a backup, for as long as `check` does not fail.
pub(super) fn wait_for_backup(
    backup: Option<&UntilBackup>,
    check: impl Fn() -> Result<(), Error>,
) -> Result<(), Error> {
    let Some(backup) = backup else {
        return Ok(());
    };
    loop {
        check()?;
        match backup.recv_timeout(Duration::from_millis(20)) {
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Ok(never) => match never {},
        }
    }
}
/// Worker result, reconciled on the mutable document owner before acknowledgement.
pub(super) struct SaveCompletion {
    baseline: Option<Baseline>,
    /// See [`Learned::warned`].
    mark: Option<Box<Mark>>,
    found: Option<FoundAt>,
    /// The document has noted that this save writes its text.
    is_noted: bool,
    /// It was the next try of a save that had no answer to its last step.
    is_next_try: bool,
    report: SaveReport,
}

impl SaveCompletion {
    /// A confirmed copy leaves the source document's path and dirty baseline intact.
    pub(super) fn keep_source(mut self) -> Self {
        self.baseline = None;
        self
    }
}

impl SaveTask {
    fn is_to_own_file(&self) -> bool {
        !matches!(self.target, SaveTarget::New(_))
    }

    /// Save to the server with these files, when there are any.
    pub(super) fn on_server(mut self, files: Option<Files>, earlier: Earlier) -> Self {
        self.files = files;
        self.earlier = earlier;
        self
    }

    /// Wait for this backup before the last steps.
    pub(super) fn after(mut self, backup: Option<UntilBackup>) -> Self {
        self.backup = backup;
        self
    }

    /// Perform all potentially slow filesystem work using immutable read handles.
    pub(super) fn run(self, cancel: &Cancellation, profile: Option<&Path>) -> SaveCompletion {
        // As long as nobody could look, the text of an earlier try can be there.
        let mut learned = Learned {
            committed: self.earlier.is_open(),
            ..Learned::default()
        };
        let result = self.save_inner(cancel, profile, &mut learned);
        let (baseline, outcome, error) = match result {
            Ok(baseline) => (Some(baseline), SaveOutcome::Saved, None),
            Err(error) if learned.committed => {
                (None, SaveOutcome::CommittedDurabilityUncertain, Some(error))
            }
            Err(error) => (None, SaveOutcome::NotCommitted, Some(error)),
        };
        let supplied = self.baseline.as_ref().map(|baseline| &baseline.supplied);
        let found = learned.place.zip(supplied);
        SaveCompletion {
            baseline,
            mark: learned.warned,
            found: found.map(|(resolved, supplied)| FoundAt {
                supplied: supplied.clone(),
                resolved,
                is_warned: matches!(self.target, SaveTarget::Overwrite(_)),
            }),
            is_noted: self.is_to_own_file() || self.is_noted,
            is_next_try: self.earlier.is_open(),
            report: SaveReport {
                document: self.document,
                revision: self.revision,
                outcome,
                error,
            },
        }
    }
    /// Execute the ordered preflight/staging/conflict/publication/acknowledgement protocol.
    fn save_inner(
        &self,
        cancel: &Cancellation,
        profile: Option<&Path>,
        learned: &mut Learned,
    ) -> Result<Baseline, Error> {
        cancel.check()?;
        let store = &self.reader;
        let target = &self.target;
        let _buffers = store
            .source
            .resources
            .buffers
            .acquire(store.source.limits.text_page_bytes * 4 + (256 << 10))?;
        let expected = match target {
            SaveTarget::Current | SaveTarget::Overwrite(_) => Some(
                self.baseline
                    .as_ref()
                    .ok_or(Error::SaveAsRequired("unnamed document"))?,
            ),
            SaveTarget::New(_) => None,
        };
        if let Some(files) = &self.files {
            let save = ServerSave {
                files,
                reader: store,
                state: self.state,
                cancel,
                profile,
                earlier: self.earlier,
                excluded: &self.excluded,
                backup: self.backup.as_ref(),
            };
            return match (target, expected, &self.mark) {
                (SaveTarget::Current | SaveTarget::Overwrite(_), Some(baseline), Some(mark)) => {
                    let look = Look {
                        baseline,
                        mark,
                        folder: self.folder.as_deref().ok_or(Error::CorruptStorage)?,
                        headroom: store.source.limits.disk_reserve_bytes,
                    };
                    save.run_marked(target, &look, learned)
                }
                _ => save.run(target, expected, learned),
            };
        }
        if expected.is_some_and(|baseline| baseline.place == Place::Server) {
            return Err(Error::Disconnected);
        }
        // Nothing on this computer can say yet that the file is to be replaced.
        if expected.is_some() && self.mark.is_some() {
            return Err(Error::SaveConflict);
        }
        let supplied = match target {
            SaveTarget::Current | SaveTarget::Overwrite(_) => expected
                .expect("current target has baseline")
                .supplied
                .clone(),
            SaveTarget::New(path) if path.is_absolute() => path.clone(),
            SaveTarget::New(path) => std::env::current_dir()?.join(path),
        };
        let destination = if let Some(baseline) = expected {
            baseline.resolved.clone()
        } else {
            canonical_name(&supplied)?
        };
        self.check_export_target(&supplied, &destination)?;
        let parent_path = destination.parent().ok_or(Error::InvalidRange)?;
        let parent = File::open(parent_path)?;
        let parent_version = Version::of(&parent.metadata()?);
        if let Some(baseline) = expected {
            check_destination(baseline, store, cancel)?;
        } else {
            match fs::symlink_metadata(&destination) {
                Ok(_) => return Err(Error::SaveConflict),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
        }
        let raw_length = self
            .state
            .root
            .entry
            .bytes
            .checked_add(if self.state.format.bom { 3 } else { 0 })
            .ok_or(Error::ResourceLimit("save length overflow"))?;
        platform::reserve(&parent, raw_length, store.source.limits.disk_reserve_bytes)?;
        let staging = tempfile::Builder::new()
            .prefix(".ede-save-")
            .tempdir_in(parent_path)?;
        platform::secure_directory(staging.path())?;
        let mut output = tempfile::Builder::new()
            .prefix("output-")
            .tempfile_in(staging.path())?;
        output
            .as_file()
            .set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        let mut dirty_bytes = 0;
        stream(store, self.state, cancel, |bytes| {
            store.source.check(IoPoint::Write)?;
            output.write_all(bytes)?;
            dirty_bytes += bytes.len();
            if dirty_bytes >= 8 << 20 {
                store.source.check(IoPoint::Sync)?;
                output.as_file().sync_data()?;
                dirty_bytes = 0;
            }
            Ok(())
        })?;
        store.source.check(IoPoint::Metadata)?;
        if let Some(baseline) = expected {
            let (original, _, version) = platform::open(&baseline.supplied)?;
            if version != baseline.version {
                return Err(Error::SaveConflict);
            }
            platform::preserve(&original, output.as_file(), &baseline.version)?;
        }
        // Reject inherited metadata too; it must not silently alter the replacement policy.
        platform::replaceable(
            output.as_file(),
            &Version::of(&output.as_file().metadata()?),
        )?;
        store.source.check(IoPoint::Flush)?;
        output.flush()?;
        store.source.check(IoPoint::Sync)?;
        output.as_file().sync_all()?;
        if let Some(baseline) = expected {
            check_destination(baseline, store, cancel)?;
        }
        wait_for_backup(self.backup.as_ref(), || cancel.check())?;
        store.source.check(IoPoint::Publish)?;
        // Cooperating editors share this lock from the final baseline check through verification.
        let publication = profile
            .map(crate::recovery::open_file_save_lock)
            .transpose()?;
        let _publication_guard = publication
            .as_ref()
            .map(|file| crate::recovery::lock_file(file, cancel))
            .transpose()
            .map_err(|error| {
                if cancel.is_cancelled() {
                    Error::Cancelled
                } else {
                    Error::Io(error)
                }
            })?;
        cancel.check()?;
        if !Version::of(&fs::metadata(parent_path)?).same_object(&parent_version) {
            return Err(Error::SaveConflict);
        }
        // Fault hooks may interleave external writers. Recheck after the final hook too.
        if let Some(baseline) = expected {
            check_destination(baseline, store, cancel)?;
        }
        self.check_export_target(&supplied, &destination)?;
        cancel.check()?;
        let staged_version = Version::of(&output.as_file().metadata()?);
        let published = if expected.is_some() {
            output
                .persist(&destination)
                .map_err(|error| Error::Io(error.error))?
        } else {
            output.persist_noclobber(&destination).map_err(|error| {
                if error.error.kind() == io::ErrorKind::AlreadyExists {
                    Error::SaveConflict
                } else {
                    Error::Io(error.error)
                }
            })?
        };
        learned.committed = true;
        store.source.check(IoPoint::DirectorySync)?;
        parent.sync_all()?;
        store.source.check(IoPoint::Verify)?;
        let version = Version::of(&published.metadata()?);
        if !version.unchanged_after_rename(&staged_version)
            || Version::of(&fs::metadata(&destination)?) != version
            || fs::canonicalize(&supplied)? != destination
        {
            return Err(Error::SaveConflict);
        }
        let baseline = Baseline {
            state: self.state,
            supplied,
            resolved: destination,
            version,
            place: Place::Here,
            moved: false,
        };
        // The published descriptor is externally writable. Its freshly observed metadata
        // cannot by itself prove that it still contains the state we serialized. Compare
        // against private bytes too, ignoring cancellation after name publication.
        check_destination(&baseline, store, &Cancellation::default())?;
        Ok(baseline)
    }

    fn check_export_target(&self, supplied: &Path, destination: &Path) -> Result<(), Error> {
        for source in self.excluded.iter().flatten() {
            if source == supplied
                || names_source(source, destination)
                || canonical_name(supplied)? != destination
            {
                return Err(Error::SaveConflict);
            }
        }
        Ok(())
    }
}

fn canonical_name(path: &Path) -> Result<PathBuf, Error> {
    let parent = path.parent().ok_or(Error::InvalidRange)?;
    let name = path.file_name().ok_or(Error::InvalidRange)?;
    Ok(fs::canonicalize(parent)?.join(name))
}

/// A dangling leaf symlink can still name a forbidden log destination.
fn names_source(source: &Path, destination: &Path) -> bool {
    let mut path = source.to_owned();
    for _ in 0..40 {
        if path == destination || canonical_name(&path).is_ok_and(|path| path == destination) {
            return true;
        }
        let Ok(target) = fs::read_link(&path) else {
            break;
        };
        path = path.parent().unwrap_or_else(|| Path::new("")).join(target);
    }
    false
}
/// Stream preserved BOM followed by logical text using one bounded buffer.
fn stream(
    store: &Reader,
    state: State,
    cancel: &Cancellation,
    mut sink: impl FnMut(&[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    if state.format.bom {
        sink(&[0xef, 0xbb, 0xbf])?;
    }
    let mut offset = 0;
    let mut buffer = vec![0; store.source.limits.text_page_bytes];
    while offset < state.root.entry.bytes {
        cancel.check()?;
        let count = (state.root.entry.bytes - offset).min(buffer.len() as u64) as usize;
        store.read(state, offset, &mut buffer[..count])?;
        sink(&buffer[..count])?;
        offset += count as u64;
    }
    Ok(())
}
/// Match identity/version, symlink resolution, advanced metadata and complete immutable bytes.
fn check_destination(
    baseline: &Baseline,
    store: &Reader,
    cancel: &Cancellation,
) -> Result<(), Error> {
    cancel.check()?;
    let (file, resolved, version) =
        platform::open(&baseline.supplied).map_err(|error| match error {
            Error::Io(ref io) if io.kind() != io::ErrorKind::NotFound => error,
            _ => Error::SaveConflict,
        })?;
    if resolved != baseline.resolved || version != baseline.version {
        return Err(Error::SaveConflict);
    }
    store.source.check(IoPoint::Metadata)?;
    platform::replaceable(&file, &version)?;
    let mut offset = 0;
    let mut actual = vec![0; store.source.limits.text_page_bytes];
    stream(store, baseline.state, cancel, |bytes| {
        store.source.check(IoPoint::Read)?;
        file.read_exact_at(&mut actual[..bytes.len()], offset)?;
        if bytes != &actual[..bytes.len()] {
            return Err(Error::SaveConflict);
        }
        offset += bytes.len() as u64;
        Ok(())
    })?;
    if offset != version.len
        || Version::of(&file.metadata()?) != version
        || fs::canonicalize(&baseline.supplied)? != resolved
        || Version::of(&fs::metadata(Path::new(&resolved))?) != version
    {
        return Err(Error::SaveConflict);
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{
        Edit, FaultInjector, OpenOptions, TextRange, platform::free_space_override,
    };
    use std::sync::Arc;

    #[derive(Debug)]
    struct RetargetAtPublish {
        alias: PathBuf,
        next: PathBuf,
    }

    impl FaultInjector for RetargetAtPublish {
        fn check(&self, point: IoPoint) -> io::Result<()> {
            if point == IoPoint::Publish {
                fs::remove_file(&self.alias)?;
                std::os::unix::fs::symlink(&self.next, &self.alias)?;
            }
            Ok(())
        }
    }

    /// The file system `path` is on, as its device and inode.
    fn identity(path: &Path) -> (u64, u64) {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::metadata(path).unwrap();
        (metadata.dev(), metadata.ino())
    }

    /// A free-space report of `free` bytes for the directory `path` only.
    fn low_at(path: &Path, free: u64) -> impl Fn(&File) -> Option<u64> + 'static {
        use std::os::unix::fs::MetadataExt;
        let target = identity(path);
        move |file| {
            let metadata = file.metadata().ok()?;
            ((metadata.dev(), metadata.ino()) == target).then_some(free)
        }
    }

    /// Names in `directory`, sorted.
    fn listing(directory: &Path) -> Vec<std::ffi::OsString> {
        let mut names: Vec<_> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    }

    /// `source` holding `text`, opened with `headroom` bytes of disk reserve
    /// and its private storage in `work`, then edited to `edited`.
    fn edited(source: &Path, work: &Path, headroom: u64, edited: &str) -> Document {
        fs::write(source, b"before").unwrap();
        let mut options = OpenOptions {
            working_directory: Some(work.to_owned()),
            ..OpenOptions::default()
        };
        options.limits.disk_reserve_bytes = headroom;
        let mut document =
            Document::open(source, options, &Cancellation::default(), |_| {}).unwrap();
        let cancel = Cancellation::default();
        document
            .apply(
                document.revision(),
                [Edit {
                    range: TextRange::new(0, 6).unwrap(),
                    text: edited,
                }],
                &cancel,
            )
            .unwrap();
        document
    }

    /// M1: Save needs the document's length plus the headroom free beside
    /// the file. One byte short, it is refused before anything is staged:
    /// the directory, the file and the edits are as they were. With exactly
    /// enough it saves.
    #[test]
    fn save_needs_length_plus_headroom_beside_the_file() {
        let directory = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let path = directory.path().join("source");
        let mut document = edited(&path, work.path(), 1000, "after");
        let needed = 5 + 1000;
        let before = listing(directory.path());
        let report = free_space_override::with(low_at(directory.path(), needed - 1), || {
            document.save(
                &document.snapshot().unwrap(),
                SaveTarget::Current,
                &Cancellation::default(),
            )
        });
        assert_eq!(report.outcome, SaveOutcome::NotCommitted);
        assert!(
            matches!(
                report.error,
                Some(Error::ResourceLimit("insufficient working disk space"))
            ),
            "{:?}",
            report.error
        );
        assert_eq!(listing(directory.path()), before);
        assert_eq!(fs::read(&path).unwrap(), b"before");
        assert!(document.is_dirty());
        let report = free_space_override::with(low_at(directory.path(), needed), || {
            document.save(
                &document.snapshot().unwrap(),
                SaveTarget::Current,
                &Cancellation::default(),
            )
        });
        assert_eq!(report.outcome, SaveOutcome::Saved, "{:?}", report.error);
        assert_eq!(fs::read(&path).unwrap(), b"after");
    }

    /// M1: Save As checks the free space where it writes, its destination's
    /// file system. Low space there refuses it with nothing written; low
    /// space beside the source does not.
    #[test]
    fn save_as_checks_headroom_on_its_destination() {
        let sources = tempfile::tempdir().unwrap();
        let destinations = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let path = sources.path().join("source");
        let mut document = edited(&path, work.path(), 1000, "after");
        let copy = destinations.path().join("copy");
        let save_as = |document: &mut Document| {
            document.save(
                &document.snapshot().unwrap(),
                SaveTarget::New(copy.clone()),
                &Cancellation::default(),
            )
        };
        let report =
            free_space_override::with(low_at(destinations.path(), 0), || save_as(&mut document));
        assert_eq!(report.outcome, SaveOutcome::NotCommitted);
        assert!(
            matches!(
                report.error,
                Some(Error::ResourceLimit("insufficient working disk space"))
            ),
            "{:?}",
            report.error
        );
        assert!(listing(destinations.path()).is_empty());
        assert_eq!(fs::read(&path).unwrap(), b"before");
        let report =
            free_space_override::with(low_at(sources.path(), 0), || save_as(&mut document));
        assert_eq!(report.outcome, SaveOutcome::Saved, "{:?}", report.error);
        assert_eq!(fs::read(&copy).unwrap(), b"after");
        assert_eq!(fs::read(&path).unwrap(), b"before");
    }

    #[test]
    fn export_refuses_new_source_alias_at_publication() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("old");
        let next = root.path().join("next");
        let alias = root.path().join("alias");
        fs::create_dir(&old).unwrap();
        fs::create_dir(&next).unwrap();
        std::os::unix::fs::symlink(&old, &alias).unwrap();

        let mut document = Document::new(OpenOptions {
            faults: Some(Arc::new(RetargetAtPublish {
                alias: alias.clone(),
                next: next.clone(),
            })),
            ..OpenOptions::default()
        })
        .unwrap();
        let cancel = Cancellation::default();
        document
            .apply(
                document.revision(),
                [Edit {
                    range: TextRange::new(0, 0).unwrap(),
                    text: "retained",
                }],
                &cancel,
            )
            .unwrap();
        let snapshot = document.snapshot().unwrap();
        let target = next.join("source.log");
        let report = snapshot.export_retained(
            target.clone(),
            [Some(&alias.join("source.log")), None],
            Ok(None),
            Earlier::Nothing,
            &cancel,
        );
        assert_eq!(report.outcome, SaveOutcome::NotCommitted);
        assert!(matches!(report.error, Some(Error::SaveConflict)));
        assert!(!target.exists());
    }

    #[test]
    fn export_cannot_recreate_a_dangling_follower_target() {
        let root = tempfile::tempdir().unwrap();
        let alias = root.path().join("link.log");
        let target = root.path().join("target.log");
        std::os::unix::fs::symlink("target.log", &alias).unwrap();
        let snapshot = Document::new(OpenOptions::default())
            .unwrap()
            .snapshot()
            .unwrap();
        let report = snapshot.export_retained(
            target.clone(),
            [Some(&alias), None],
            Ok(None),
            Earlier::Nothing,
            &Cancellation::default(),
        );
        assert!(matches!(report.error, Some(Error::SaveConflict)));
        assert!(!target.exists());
    }
}
