//! Files on a server: read as a whole into the working folder, and saved with
//! the care of a local save (see [`super::save`]).
//!
//! The connection is not kept here. Who asks for work passes the [`Files`] of
//! the connection that there is at that moment.

use super::{
    Cancellation, Error,
    history::State,
    index::Validator,
    kept::{Found, Mark, There, Warned, Warning, are_same, leads_to},
    model::{Baseline, Place},
    platform::{self, Version},
    save::{Earlier, Learned, SaveTarget, UntilBackup, wait_for_backup},
    source::Reader,
};
use crate::ssh::{
    command::Busy,
    files::{self, Attributes, Files, New, Step},
    loss::Loss,
};
use std::{
    cell::Cell,
    ffi::OsStr,
    fs::File,
    io,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;

/// How long the last steps of a save may take, on a slow line too. Other saves
/// to servers wait for them.
const LAST_STEPS: Duration = Duration::from_secs(600);
/// How often a save that waits for them looks again.
const LOCK_RETRY: Duration = Duration::from_millis(5);
/// How long the user waits for them after giving the save up.
const GIVEN_UP: Duration = Duration::from_secs(5);
/// Two times of a server that are no further apart can be the same moment.
const SAME_TIME: i64 = 2;
/// A text that is compared in less time than this can be compared right before the
/// swap.
const QUICK: Duration = Duration::from_millis(500);

impl From<files::Error> for Error {
    fn from(error: files::Error) -> Self {
        match error {
            files::Error::Gone => Self::Disconnected,
            files::Error::Stopped => Self::Cancelled,
            files::Error::Here(error) => Self::Io(error),
            files::Error::NoSuchFile => {
                Self::Io(io::Error::new(io::ErrorKind::NotFound, error.to_string()))
            }
            files::Error::Denied => Self::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                error.to_string(),
            )),
            files::Error::Refused(reason) => Self::Server(reason),
        }
    }
}

/// A file of a server that was read into the folder for working files.
#[derive(Debug)]
pub struct Fetched {
    pub(super) file: NamedTempFile,
    /// How much of it the disk may not have yet.
    pub(super) unsynced: u64,
    /// The path as the user gave it, and where it leads to.
    pub(super) supplied: PathBuf,
    pub(super) resolved: PathBuf,
    pub(super) version: Version,
}

/// Read the file `path` of a server into `folder`. `progress` is told how many
/// bytes of how many are here.
pub(crate) fn fetch(
    files: &Files,
    path: &Path,
    folder: &Path,
    headroom: u64,
    cancel: &Cancellation,
    mut progress: impl FnMut(u64, u64),
) -> Result<Fetched, Error> {
    let stop = &|| cancel.is_cancelled();
    files.step(Step::Look)?;
    let resolved = files.resolve(path, stop)?;
    let look = || regular(files.look_through(&resolved, stop)?);
    let mut version = look()?;
    let file = tempfile::Builder::new()
        .prefix("ede-")
        .tempfile_in(folder)?;
    let mut unsynced = platform::Unsynced::default();
    // Once more when the file changed meanwhile.
    for _ in 0..2 {
        platform::reserve(file.as_file(), 0, version.len, headroom)?;
        file.as_file().set_len(0)?;
        files.step(Step::Read)?;
        let mut done = 0;
        progress(0, version.len);
        let mut unreadable = None;
        let mut take = |place: u64, piece: &[u8]| {
            // A file that is no text can be a very long one.
            if place == 0 {
                let is_all = piece.len() as u64 == version.len;
                unreadable = Validator::new().feed(piece, is_all).err();
                if unreadable.is_some() {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            }
            file.as_file().write_all_at(piece, place)?;
            unsynced.wrote(piece.len() as u64, file.as_file(), None)?;
            done += piece.len() as u64;
            progress(done, version.len);
            Ok(())
        };
        let is_whole = files.read(&resolved, version.len, &mut take, stop);
        if let Some(error) = unreadable {
            return Err(error);
        }
        let is_whole = is_whole?;
        files.step(Step::LookAgain)?;
        let now = look()?;
        if is_whole && now == version {
            return Ok(Fetched {
                file,
                unsynced: unsynced.bytes(),
                supplied: path.to_owned(),
                resolved,
                version,
            });
        }
        version = now;
    }
    Err(Error::Server(
        "the file kept changing while it was read".into(),
    ))
}

/// What a server says about a file, when it is a regular one.
fn regular(file: Attributes) -> Result<Version, Error> {
    if file.is_file() && file.size.is_some() {
        Ok(Version::on_server(&file))
    } else {
        Err(Error::UnsupportedType)
    }
}

/// Where `path` leads to on a server now, and what is there.
pub(super) fn observe(
    files: &Files,
    path: &Path,
    stop: files::Stop,
) -> Result<(PathBuf, Version), Error> {
    files.step(Step::Watch)?;
    let resolved = files.resolve(path, stop)?;
    let version = regular(files.look(&resolved, stop)?)?;
    Ok((resolved, version))
}

/// The text of a document as it is in a file: with its byte-order mark.
struct Text<'a> {
    reader: &'a Reader,
    state: State,
}

const MARK: [u8; 3] = [0xef, 0xbb, 0xbf];

impl Text<'_> {
    fn mark(&self) -> &'static [u8] {
        if self.state.format.bom { &MARK } else { &[] }
    }

    fn len(&self) -> u64 {
        self.state.root.entry.bytes + self.mark().len() as u64
    }

    /// Fill `piece` with the bytes from `place` on.
    fn read(&self, place: u64, piece: &mut [u8]) -> Result<(), Error> {
        let mark = self.mark();
        let start = usize::try_from(place).unwrap_or(usize::MAX);
        let of_mark = mark.get(start..).unwrap_or_default();
        let (first, rest) = piece.split_at_mut(of_mark.len().min(piece.len()));
        first.copy_from_slice(&of_mark[..first.len()]);
        if rest.is_empty() {
            return Ok(());
        }
        let offset = place + first.len() as u64 - mark.len() as u64;
        self.reader.read(self.state, offset, rest)
    }
}

/// Carry an error of the storage through a call that only knows those of the
/// system.
fn through<T>(result: Result<T, Error>, kept: &mut Option<Error>) -> io::Result<T> {
    result.map_err(|error| {
        *kept = Some(error);
        io::Error::other("see the kept error")
    })
}

/// How long a save waits for its last steps. The swap can not be taken back, so
/// that giving the save up does not end them at once.
struct Patience<'a> {
    cancel: &'a Cancellation,
    began: Instant,
    limit: Duration,
    /// Since when the save is given up.
    given_up: Cell<Option<Instant>>,
}

impl Patience<'_> {
    fn is_at_its_end(&self) -> bool {
        if self.given_up.get().is_none() && self.cancel.is_cancelled() {
            self.given_up.set(Some(Instant::now()));
        }
        let given_up = self.given_up.get();
        self.began.elapsed() >= self.limit || given_up.is_some_and(|at| at.elapsed() >= GIVEN_UP)
    }
}

/// When the text of the old file was looked at. A server gives whole seconds, so a change
/// in the same second as the one before it leaves no sign in the time.
struct OldText {
    /// The time that the server gives for its last change.
    changed: i64,
    /// When the save began.
    began: Instant,
    /// A time of the server, and how long the save had run by then at most.
    clock: (i64, Duration),
    /// How long the save had run when the text was compared last.
    compared: Duration,
}

impl OldText {
    /// Whether every change since the text was compared has another time. The file had
    /// that of its last change when the save began, so that no later one can have it
    /// once the seconds are over. A time that is still to come is not that of a change.
    fn is_known(&self) -> bool {
        let seconds = |time: Duration| i64::try_from(time.as_secs()).unwrap_or(i64::MAX);
        let (time, at) = self.clock;
        let began = time.saturating_sub(seconds(at).saturating_add(1));
        let compared = began
            .max(self.changed)
            .saturating_add(seconds(self.compared));
        compared > self.changed.saturating_add(SAME_TIME)
    }
}

/// What a file on a server has to have in it for a save to replace it.
#[derive(Clone, Copy)]
enum Content<'a> {
    /// The text that ede had read or saved.
    Text(State),
    /// The bytes that the user was warned about.
    Bytes(&'a File, u64),
}

/// What a save of a marked document needs besides.
pub(super) struct Look<'a> {
    pub baseline: &'a Baseline,
    pub mark: &'a Mark,
    /// The folder for a copy of the file, and what has to stay free there.
    pub folder: &'a Path,
    pub headroom: u64,
}

/// A save to a server.
pub(super) struct ServerSave<'a> {
    pub files: &'a Files,
    pub reader: &'a Reader,
    /// What to save.
    pub state: State,
    pub cancel: &'a Cancellation,
    /// The folder of the profile, which has the lock for the last steps.
    pub profile: Option<&'a Path>,
    pub earlier: Earlier,
    /// The paths of files that it must not take the names of, even while
    /// nothing is there.
    pub excluded: &'a [Option<PathBuf>],
    /// What it waits for before it puts the new file in the place of the old one.
    pub backup: Option<&'a UntilBackup>,
}

/// What became of the earlier try of a save.
enum Arrived {
    /// The file has its text.
    Yes(Baseline),
    /// The file has another one.
    No,
    /// The path leads to another file, or to none. Nobody knows what the one has that
    /// it was for.
    Elsewhere,
}

impl ServerSave<'_> {
    pub(super) fn run(
        &self,
        target: &SaveTarget,
        baseline: Option<&Baseline>,
        learned: &mut Learned,
    ) -> Result<Baseline, Error> {
        if self.earlier.is_open() {
            let arrived = self.arrived(target, baseline)?;
            learned.committed = false;
            match arrived {
                Arrived::Yes(saved) => return Ok(saved),
                Arrived::Elsewhere => return Err(Error::SaveConflict),
                Arrived::No if self.earlier == Earlier::OnlyLook => {
                    return Err(Error::DidNotArrive);
                }
                Arrived::No => {}
            }
        }
        let saved = match (target, baseline) {
            (SaveTarget::New(path), _) => self.create(path, &mut learned.committed),
            (SaveTarget::Current, Some(baseline)) if baseline.place == Place::Server => {
                self.replace(baseline, Content::Text(baseline.state), learned)
            }
            (SaveTarget::Current, _) => Err(Error::SaveAsRequired("unnamed document")),
            (SaveTarget::Overwrite(_), _) => Err(Error::SaveConflict),
        };
        saved.map_err(|error| self.explained(error))
    }

    fn explained(&self, error: Error) -> Error {
        match error {
            Error::Cancelled if !self.is_stopped() => {
                Error::Server(format!("{} takes too long to answer", self.files.server()))
            }
            error => error,
        }
    }

    /// Save a document with kept edits to a file that has changed since, or
    /// rather say what is there now: only an overwrite saves, and only when
    /// that is what the user was warned about.
    ///
    /// A save can have found another file after the warning that the user has
    /// answered. Then they are asked about that one.
    pub(super) fn run_marked(
        &self,
        target: &SaveTarget,
        look: &Look,
        learned: &mut Learned,
    ) -> Result<Baseline, Error> {
        let mut is_answered = true;
        if let SaveTarget::Overwrite(number) = target {
            is_answered = *number == look.mark.number;
        }
        if matches!(target, SaveTarget::Overwrite(_))
            && is_answered
            && let Some(version) = &look.mark.warned
        {
            match self.overwrite(look.baseline, version, learned) {
                Ok(None) => {}
                Ok(Some(saved)) => return Ok(saved),
                Err(error) => return Err(self.explained(error)),
            }
        }
        let (mut warning, mark) = self.look(look)?;
        learned.committed = false;
        warning.again |= !is_answered;
        learned.warned = Some(Box::new(mark));
        Err(Error::ChangedMeanwhile(Box::new(warning)))
    }

    /// Put the text in the place of the `version` that the user was warned
    /// about. `None` when that is not there any more. A second try only looks whether
    /// the first one did that: it was asked for at one moment and does not come later
    /// by itself.
    fn overwrite(
        &self,
        baseline: &Baseline,
        version: &Warned,
        learned: &mut Learned,
    ) -> Result<Option<Baseline>, Error> {
        let bytes = File::open(&*version.bytes)?;
        let content = Content::Bytes(&bytes, bytes.metadata()?.len());
        let expected = Baseline {
            resolved: version.resolved.clone(),
            version: version.version.clone(),
            moved: version.moved,
            ..baseline.clone()
        };
        if !self.earlier.is_open() {
            return match self.replace(&expected, content, learned) {
                Err(Error::SaveConflict) if !learned.committed => Ok(None),
                saved => saved.map(Some),
            };
        }
        match self.arrived(&SaveTarget::Current, Some(&expected))? {
            Arrived::Yes(saved) => return Ok(Some(saved)),
            Arrived::No => {}
            // That stays open until the user has been told what is there now.
            Arrived::Elsewhere => return Ok(None),
        }
        let stop = &|| self.is_stopped();
        let is_same = self
            .check_same(&expected, stop)
            .and_then(|resolved| self.compare(&resolved, content, stop));
        learned.committed = !matches!(is_same, Ok(()) | Err(Error::SaveConflict));
        match is_same {
            Ok(()) => Err(Error::DidNotArrive),
            Err(Error::SaveConflict) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Read what the server has now, for the user to decide.
    fn look(&self, look: &Look) -> Result<(Warning, Mark), Error> {
        let Look {
            baseline,
            mark,
            folder,
            headroom,
        } = *look;
        let supplied = &baseline.supplied;
        let read = fetch(
            self.files,
            supplied,
            folder,
            headroom,
            self.cancel,
            |_, _| {},
        );
        let nothing = |found| {
            let number = mark.number + 1;
            let warning = Warning {
                number,
                again: mark.warned.is_some(),
                found,
            };
            let mark = Mark {
                warned: None,
                number,
            };
            Ok((warning, mark))
        };
        let leads_there =
            |resolved: &Path| leads_to(resolved, &baseline.resolved, baseline.moved, supplied);
        // Also of something that can not be read.
        let stop = &|| self.is_stopped();
        match self.files.resolve(supplied, stop) {
            Ok(resolved) if !leads_there(&resolved) => return nothing(Found::Elsewhere),
            Err(error @ (files::Error::Gone | files::Error::Stopped)) => return Err(error.into()),
            _ => {}
        }
        let file = match read {
            Err(Error::UnsupportedType) => return nothing(Found::NotAFile),
            read => match There::of(read)? {
                There::File(file) => *file,
                There::Gone => return nothing(Found::Gone),
                There::Unclear(reason) => return nothing(Found::Unreadable(reason)),
            },
        };
        let again = match &mark.warned {
            None => false,
            Some(before) => {
                before.version != file.version
                    || !are_same(
                        &File::open(&*before.bytes)?,
                        file.file.as_file(),
                        self.cancel,
                    )?
            }
        };
        let found = Found::File {
            len: file.version.len,
            modified: file.version.modified_on_server(),
        };
        let is_new = again || mark.warned.is_none();
        let number = mark.number + u64::from(is_new);
        let warning = Warning {
            number,
            again,
            found,
        };
        let mark = Mark {
            warned: Some(Warned::new(file)),
            number,
        };
        Ok((warning, mark))
    }

    /// Look whether the earlier try has put the text into the file. A file that has the
    /// same text elsewhere is another one: the path can be a link, or go through one,
    /// that leads there only since.
    fn arrived(&self, target: &SaveTarget, baseline: Option<&Baseline>) -> Result<Arrived, Error> {
        let (supplied, replaced) = match (target, baseline) {
            (SaveTarget::New(path), _) => (path, None),
            (_, Some(baseline)) => (&baseline.supplied, Some(baseline)),
            (_, None) => return Ok(Arrived::No),
        };
        let stop = &|| self.is_stopped();
        self.files.step(Step::Arrived)?;
        let look = || match observe(self.files, supplied, stop) {
            Err(Error::UnsupportedType) => Ok(None),
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            found => found.map(Some),
        };
        let seen = match (look()?, replaced) {
            (None, None) => return Ok(Arrived::No),
            (None, Some(_)) => return Ok(Arrived::Elsewhere),
            (Some((resolved, _)), Some(replaced)) if !is_place_of(replaced, &resolved) => {
                return Ok(Arrived::Elsewhere);
            }
            (Some(seen), _) => seen,
        };
        match self.compare(&seen.0, Content::Text(self.state), stop) {
            Err(Error::SaveConflict) => return Ok(Arrived::No),
            compared => compared?,
        }
        self.files.step(Step::LookAgain)?;
        if look()?.as_ref() != Some(&seen) {
            return Ok(Arrived::No);
        }
        Ok(Arrived::Yes(Baseline {
            state: self.state,
            supplied: supplied.clone(),
            resolved: seen.0,
            version: seen.1,
            place: Place::Server,
            moved: false,
        }))
    }

    fn text(&self) -> Text<'_> {
        Text {
            reader: self.reader,
            state: self.state,
        }
    }

    fn is_stopped(&self) -> bool {
        self.cancel.is_cancelled()
    }

    fn patience(&self) -> Patience<'_> {
        Patience {
            cancel: self.cancel,
            began: Instant::now(),
            #[cfg(not(test))]
            limit: LAST_STEPS,
            #[cfg(test)]
            limit: tests::LIMIT.get().unwrap_or(LAST_STEPS),
            given_up: Cell::new(None),
        }
    }

    /// Put a new file in the place of the one that `baseline` describes, which
    /// has to have this `content`.
    fn replace(
        &self,
        baseline: &Baseline,
        content: Content,
        learned: &mut Learned,
    ) -> Result<Baseline, Error> {
        let began = Instant::now();
        let stop = &|| self.is_stopped();
        let files = self.files;
        let server = files.server();
        files.step(Step::Same)?;
        let was_moved = baseline.moved;
        let mut baseline = baseline.clone();
        baseline.locate(self.check_same(&baseline, stop)?);
        let baseline = &baseline;
        self.check_stays(&baseline.resolved)?;
        self.compare(&baseline.resolved, content, stop)?;
        learned.place = was_moved.then(|| baseline.resolved.clone());

        files.step(Step::Faithful)?;
        if baseline.version.mode & 0o7000 != 0 {
            return Err(Error::SaveAsRequired("special permissions or flags"));
        }
        self.check_loss(files.loss(&baseline.resolved, stop)?)?;
        if !files.can_replace()? {
            return Err(Error::Server(format!(
                "Save As required: {server} cannot replace a file in one step"
            )));
        }

        let folder = baseline.resolved.parent().ok_or(Error::InvalidRange)?;
        let mut new = self.new_file(folder, baseline.version.mode)?;
        // Before the text is there, and before the permissions that make such a
        // list count.
        match files.inherited(new.path(), stop)? {
            Loss::None | Loss::Flags => {}
            Loss::Unknown => return Err(self.is_unclear()),
            Loss::Links | Loss::AccessList => {
                return Err(Error::Server(format!(
                    "Save As required: the folder on {server} gives a new file an access list"
                )));
            }
        }
        self.write(&new)?;
        files.step(Step::Permissions)?;
        let written = preserve(&new, &baseline.version, stop)?;
        self.check_written(&written)?;
        let mut old = OldText {
            changed: baseline.version.modified.0,
            began,
            clock: (written.modified.0, began.elapsed()),
            compared: Duration::ZERO,
        };
        files.step(Step::Sync)?;
        new.finish(stop)?;

        wait_for_backup(self.backup, || self.check_goes_on())?;
        let lock = self
            .profile
            .map(crate::recovery::open_server_save_lock)
            .transpose()?;
        let (_guard, last) = loop {
            let guard = lock.as_ref().map(|lock| self.wait_for(lock)).transpose()?;
            let last = self.patience();
            let stop = &|| self.is_stopped() || last.is_at_its_end();
            files.step(Step::SameAgain)?;
            let loss = self.look_once_more(&baseline.resolved, content, &mut old, stop)?;
            // A file that has changed says so first.
            self.check_same(baseline, stop)?;
            match loss {
                Ok(loss) => {
                    self.check_loss(loss)?;
                    break (guard, last);
                }
                // A search can be all that the server allows beside the files. Other
                // saves do not wait for that.
                Err(busy) => {
                    drop(guard);
                    files.wait_for_turn(busy, &|| self.is_stopped())?;
                }
            }
        };
        self.cancel.check()?;

        files.step(Step::Swap)?;
        self.named(&last, &mut learned.committed, |stop| {
            new.replace(&baseline.resolved, stop)
        })?;
        let supplied = &baseline.supplied;
        let place = (&**supplied, None);
        self.confirm(supplied, place, &baseline.resolved, &written, &last)
    }

    /// Whether the old file still has this `content`, and what it would lose now: somebody
    /// can have given it another name while the new text was on its way, and nothing else
    /// shows that.
    ///
    /// The text can take long to read, so that the other question comes after it.
    fn look_once_more(
        &self,
        path: &Path,
        content: Content,
        old: &mut OldText,
        stop: files::Stop,
    ) -> Result<Result<Loss, Busy>, Error> {
        loop {
            let start = old.began.elapsed();
            if !old.is_known() {
                self.files.step(Step::Compare)?;
                old.compared = start;
                self.compare(path, content, stop)?;
            }
            let is_quick = old.began.elapsed().saturating_sub(start) < QUICK;
            let loss = self.files.loss_now(path, stop)?;
            if !matches!(loss, Ok(Loss::None)) || old.is_known() {
                return Ok(loss);
            }
            if is_quick {
                self.files.step(Step::Compare)?;
                self.compare(path, content, stop)?;
                return Ok(loss);
            }
        }
    }

    /// Another file can take the place of one that would have this `loss`.
    fn check_loss(&self, loss: Loss) -> Result<(), Error> {
        Err(match loss {
            Loss::None => return Ok(()),
            Loss::Links => Error::SaveAsRequired("multiple hard links"),
            Loss::AccessList => {
                Error::SaveAsRequired("extended attributes, ACLs or filesystem flags")
            }
            Loss::Flags => Error::SaveAsRequired("special permissions or flags"),
            Loss::Unknown => self.is_unclear(),
        })
    }

    fn is_unclear(&self) -> Error {
        Error::Server(format!(
            "Save As required: unable to check hard links and ACLs on {}",
            self.files.server()
        ))
    }

    /// Wait until no other save on a server is at its last steps. A connection
    /// that ends meanwhile ends that too: the new file has to be on the list of
    /// what is removed before the next one is there.
    fn wait_for<'b>(&self, lock: &'b File) -> Result<crate::recovery::Lock<'b>, Error> {
        loop {
            self.check_goes_on()?;
            if let Some(held) = crate::recovery::try_lock_file(lock)? {
                return Ok(held);
            }
            thread::sleep(LOCK_RETRY);
        }
    }

    /// Whether a wait still makes sense.
    fn check_goes_on(&self) -> Result<(), Error> {
        self.cancel.check()?;
        if self.files.are_gone() {
            return Err(files::Error::Gone.into());
        }
        Ok(())
    }

    /// Save to a path where nothing is.
    fn create(&self, path: &Path, committed: &mut bool) -> Result<Baseline, Error> {
        let stop = &|| self.is_stopped();
        let files = self.files;
        let folder = path.parent().ok_or(Error::InvalidRange)?;
        let name = path.file_name().ok_or(Error::InvalidRange)?;
        let resolved = files.resolve(folder, stop)?.join(name);
        for excluded in self.excluded.iter().flatten() {
            let own = |path: &Path| Some((path.parent()?.to_owned(), path.file_name()?.to_owned()));
            // A link there can lead to a name that nothing has yet.
            let is_same = excluded == path
                || *excluded == resolved
                || files
                    .resolve(excluded, stop)
                    .is_ok_and(|real| real == resolved)
                || own(excluded).is_some_and(|(folder, name)| {
                    let folder = files.resolve(&folder, stop);
                    folder.is_ok_and(|folder| folder.join(name) == resolved)
                });
            if is_same {
                return Err(Error::SaveConflict);
            }
        }
        self.check_stays(&resolved)?;
        self.check_free(&resolved)?;
        // Where every file is open to others, this one is too, as in a folder
        // of this computer.
        let mut new = self.new_file(resolved.parent().ok_or(Error::InvalidRange)?, 0o777)?;
        self.write(&new)?;
        files.step(Step::Sync)?;
        let written = regular(new.look(stop)?)?;
        self.check_written(&written)?;
        new.finish(stop)?;
        wait_for_backup(self.backup, || self.check_goes_on())?;
        files.step(Step::SameAgain)?;
        // The folder can be a link that leads elsewhere by now.
        let (now, there) = files.resolve_and_look(folder, &resolved, stop)?;
        if !is_same_path(&now?.join(name), &resolved) {
            return Err(Error::SaveConflict);
        }
        is_free(there)?;
        self.cancel.check()?;

        files.step(Step::Swap)?;
        let last = self.patience();
        let renamed = self.named(&last, committed, |stop| new.rename(&resolved, stop));
        if let Err(error) = renamed {
            // Servers do not say that the name is taken.
            let is_refused = !*committed;
            let taken = is_refused.then(|| self.check_free(&resolved).err());
            return Err(taken.flatten().unwrap_or(error));
        }
        // Only the folder: some file systems store the name in another form.
        self.confirm(path, (folder, Some(name)), &resolved, &written, &last)
    }

    /// Give the new file its name with `rename`. When that has no answer, it can
    /// have happened.
    fn named(
        &self,
        last: &Patience,
        committed: &mut bool,
        rename: impl FnOnce(files::Stop) -> Result<(), files::Error>,
    ) -> Result<(), Error> {
        let result = self.answered(rename(&|| last.is_at_its_end()));
        *committed = matches!(result, Ok(()) | Err(files::Error::Gone));
        Ok(result?)
    }

    /// The end of the patience is the end of the connection. Otherwise the
    /// server could do later what nobody expects any more.
    fn answered<T>(&self, result: Result<T, files::Error>) -> Result<T, files::Error> {
        if matches!(result, Err(files::Error::Stopped)) {
            self.files.give_up();
            return Err(files::Error::Gone);
        }
        result
    }

    /// The server has as much as it was sent.
    fn check_written(&self, written: &Version) -> Result<(), Error> {
        if written.len == self.text().len() {
            return Ok(());
        }
        let server = self.files.server();
        Err(Error::Server(format!(
            "{server} did not keep the whole text"
        )))
    }

    /// A deletion that goes on would take this file with it, just after the save
    /// has said that it is done.
    fn check_stays(&self, resolved: &Path) -> Result<(), Error> {
        if self.files.is_being_removed(resolved) {
            return Err(Error::being_deleted());
        }
        Ok(())
    }

    /// Nothing may have this name on the server.
    fn check_free(&self, path: &Path) -> Result<(), Error> {
        is_free(self.files.look(path, &|| self.is_stopped()))
    }

    /// The path leads to the same file as it did, and that looks the same.
    /// Returns where it is. After a rename in its path that can be another
    /// place, and the text tells whether it is the same file.
    fn check_same(&self, baseline: &Baseline, stop: files::Stop) -> Result<PathBuf, Error> {
        let (resolved, version) =
            observe(self.files, &baseline.supplied, stop).map_err(changed_when_missing)?;
        if !is_place_of(baseline, &resolved) || version != baseline.version {
            return Err(Error::SaveConflict);
        }
        Ok(resolved)
    }

    /// The file `path` has this `content`. Its time does not tell, as it has
    /// whole seconds only.
    fn compare(&self, path: &Path, content: Content, stop: files::Stop) -> Result<(), Error> {
        let text = |state| Text {
            reader: self.reader,
            state,
        };
        let len = match content {
            Content::Text(state) => text(state).len(),
            Content::Bytes(_, len) => len,
        };
        let read = |place: u64, piece: &mut [u8]| match content {
            Content::Text(state) => text(state).read(place, piece),
            Content::Bytes(file, _) => Ok(file.read_exact_at(piece, place)?),
        };
        let mut kept = None;
        let mut expected = Vec::new();
        let mut take = |place: u64, piece: &[u8]| {
            expected.resize(piece.len(), 0);
            let same = read(place, &mut expected).and_then(|()| {
                if expected == piece {
                    Ok(())
                } else {
                    Err(Error::SaveConflict)
                }
            });
            through(same, &mut kept)
        };
        match self.files.read(path, len, &mut take, stop) {
            Ok(true) => Ok(()),
            Ok(false) => Err(Error::SaveConflict),
            Err(error) => Err(kept.unwrap_or_else(|| changed_when_missing(error.into()))),
        }
    }

    /// Make a new file for the text in `folder`, which others can not read
    /// unless `may` has permissions for them.
    fn new_file(&self, folder: &Path, may: u32) -> Result<New<'_>, Error> {
        let stop = &|| self.is_stopped();
        self.files.step(Step::Room)?;
        let space = self.files.space(folder, stop)?;
        if space
            .is_some_and(|space| space <= self.text().len().saturating_add(platform::BESIDE_A_SAVE))
        {
            return Err(Error::Server(format!(
                "Insufficient disk space on {}",
                self.files.server()
            )));
        }
        self.files.step(Step::Create)?;
        let path = folder.join(files::new_name()?);
        Ok(self.files.create(path, may, stop)?)
    }

    /// Write the text into the new file.
    fn write(&self, new: &New) -> Result<(), Error> {
        self.files.step(Step::Write)?;
        let text = self.text();
        let mut kept = None;
        let mut give = |place: u64, piece: &mut [u8]| through(text.read(place, piece), &mut kept);
        let written = new.write(text.len(), &mut give, &|| self.is_stopped());
        written.map_err(|error| kept.unwrap_or_else(|| error.into()))
    }

    /// Look at the file that has the user's name now, which is `resolved`. The save
    /// has happened. `place` is what has to lead there still: a path, or that of a
    /// folder and a name in it.
    fn confirm(
        &self,
        supplied: &Path,
        (path, name): (&Path, Option<&OsStr>),
        resolved: &Path,
        written: &Version,
        last: &Patience,
    ) -> Result<Baseline, Error> {
        let stop = &|| last.is_at_its_end();
        self.files.step(Step::Confirm)?;
        let found = self.files.resolve_and_look(path, resolved, stop);
        let (now, there) = self.answered(found)?;
        let version = regular(there?)?;
        let mut now = now?;
        now.extend(name);
        let is_written = is_same_path(&now, resolved)
            && version.len == self.text().len()
            && (version.mode, version.uid, version.gid) == (written.mode, written.uid, written.gid);
        if !is_written {
            return Err(Error::SaveConflict);
        }
        // Somebody else can have been here since, or the file system has set
        // the time once more.
        if version.modified != written.modified {
            self.compare(resolved, Content::Text(self.state), stop)?;
        }
        Ok(Baseline {
            state: self.state,
            supplied: supplied.to_owned(),
            resolved: resolved.to_owned(),
            version,
            place: Place::Server,
            moved: false,
        })
    }
}

/// Nothing may be where a new file is to be.
fn is_free(there: Result<Attributes, files::Error>) -> Result<(), Error> {
    match there {
        Ok(_) => Err(Error::SaveConflict),
        Err(files::Error::NoSuchFile) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Whether the file of `baseline`, whose path leads to `resolved` now, can still be
/// there. After a rename in the path nobody knows where that is, and the text has to
/// tell.
fn is_place_of(baseline: &Baseline, resolved: &Path) -> bool {
    baseline.moved || is_same_path(&baseline.resolved, resolved)
}

/// Compared by bytes: `Path` takes some different texts for the same.
fn is_same_path(one: &Path, other: &Path) -> bool {
    one.as_os_str() == other.as_os_str()
}

/// A file that is not there, or is no file any more, has changed.
fn changed_when_missing(error: Error) -> Error {
    match error {
        Error::Io(error) if error.kind() == io::ErrorKind::NotFound => Error::SaveConflict,
        Error::UnsupportedType => Error::SaveConflict,
        error => error,
    }
}

/// Give the new file the owner, the group and the permissions of the old one.
fn preserve(new: &New, old: &Version, stop: files::Stop) -> Result<Version, Error> {
    let change = |attributes: Attributes| match new.change(attributes, stop) {
        Err(error @ (files::Error::Gone | files::Error::Stopped)) => Err(Error::from(error)),
        // What came of it is looked at below.
        _ => Ok(()),
    };
    let made = regular(new.look(stop)?)?;
    if (made.uid, made.gid) != (old.uid, old.gid) {
        change(Attributes {
            owner: Some((old.uid, old.gid)),
            ..Attributes::default()
        })?;
    }
    change(Attributes {
        mode: Some(old.mode & 0o7777),
        ..Attributes::default()
    })?;
    let now = regular(new.look(stop)?)?;
    if (now.uid, now.gid, now.mode) == (old.uid, old.gid, old.mode) {
        Ok(now)
    } else {
        Err(Error::SaveAsRequired(
            "unable to preserve ownership or permissions",
        ))
    }
}

#[cfg(test)]
pub(super) mod tests {
    //! Documents whose files are on a real server, which is this computer.

    use super::*;
    use crate::{
        document::{
            ByteOffset, Completion, Document, DocumentId, Edit, Job, OpenOptions, Request,
            Response, SaveOutcome, SaveReport, Snapshot, StorageService, TextRange,
            resources::Resources,
        },
        ssh::files::tests::Remote,
        test_support::deadline,
    };
    use std::{
        fs::{self, File},
        os::unix::fs::{MetadataExt, PermissionsExt, symlink},
        process::Command,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
            mpsc,
        },
        thread,
        time::{Duration, Instant},
    };

    const FILE_TRANSFER_ONLY: &str = "Subsystem sftp internal-sftp\nForceCommand internal-sftp\n";

    thread_local! {
        /// Takes the place of [`LAST_STEPS`] for saves on this thread.
        pub(super) static LIMIT: Cell<Option<Duration>> = const { Cell::new(None) };
    }

    /// A server, and what an Instance has here.
    pub(in crate::document) struct There {
        pub(in crate::document) remote: Remote,
        pub(in crate::document) work: tempfile::TempDir,
        profile: tempfile::TempDir,
    }

    impl There {
        pub(in crate::document) fn new() -> Option<Self> {
            Remote::new().map(Self::on)
        }

        pub(in crate::document) fn with(options: &str) -> Option<Self> {
            Remote::with(|_| options.into()).map(Self::on)
        }

        fn on(remote: Remote) -> Self {
            let profile = tempfile::tempdir().unwrap();
            fs::set_permissions(profile.path(), fs::Permissions::from_mode(0o700)).unwrap();
            Self {
                remote,
                work: tempfile::tempdir().unwrap(),
                profile,
            }
        }

        pub(in crate::document) fn fetch(&self, path: &Path) -> Result<Fetched, Error> {
            let cancel = Cancellation::default();
            let files = self.remote.files();
            fetch(&files, path, self.work.path(), 0, &cancel, |_, _| {})
        }

        fn open_path(&self, path: &Path) -> Result<Document, Error> {
            let options = OpenOptions {
                working_directory: Some(self.work.path().to_owned()),
                ..OpenOptions::default()
            };
            let resources = Resources::new(&options.limits)?;
            let fetched = self.fetch(path)?;
            Document::open_fetched(
                fetched,
                options,
                resources,
                &Cancellation::default(),
                |_| {},
            )
        }

        pub(in crate::document) fn open(&self, name: &str) -> Document {
            self.open_path(&self.remote.path(name)).unwrap()
        }

        pub(in crate::document) fn save_to(
            &self,
            document: &mut Document,
            target: SaveTarget,
        ) -> SaveReport {
            self.save_as(document, target, false)
        }

        pub(in crate::document) fn save_as(
            &self,
            document: &mut Document,
            target: SaveTarget,
            was_cut: bool,
        ) -> SaveReport {
            let snapshot = document.snapshot().unwrap();
            let task = document.prepare_save(&snapshot, target).unwrap();
            let files = Some(self.remote.files());
            let done = task
                .on_server(files, Earlier::of(was_cut, 0))
                .run(&Cancellation::default(), Some(self.profile.path()));
            document.finish_save(done)
        }

        /// Save again after a save that had no answer to its last step.
        fn save_again(&self, document: &mut Document) -> SaveReport {
            self.save_as(document, SaveTarget::Current, true)
        }

        pub(in crate::document) fn save(&self, document: &mut Document) -> SaveReport {
            self.save_to(document, SaveTarget::Current)
        }

        fn observe(&self, path: &Path) -> crate::document::FileObservation {
            let files = self.remote.files();
            crate::document::observe_on(&files, path, &Cancellation::default()).unwrap()
        }

        /// What a save does that has to fail before the swap.
        #[track_caller]
        fn refused(&self, document: &mut Document) -> String {
            let report = self.save(document);
            assert_eq!(report.outcome, SaveOutcome::NotCommitted);
            assert!(document.is_dirty());
            report.error.unwrap().to_string()
        }

        /// What saves do from now on.
        fn steps(&self) -> Arc<Mutex<Vec<Step>>> {
            let steps = Arc::<Mutex<Vec<Step>>>::default();
            let seen = steps.clone();
            self.remote.files().at_each_step(move |step| {
                seen.lock().unwrap().push(step);
                Ok(())
            });
            steps
        }

        pub(in crate::document) fn is_work_empty(&self) -> bool {
            fs::read_dir(self.work.path()).unwrap().next().is_none()
        }

        pub(in crate::document) fn read(&self, name: &str) -> Vec<u8> {
            fs::read(self.remote.path(name)).unwrap()
        }
    }

    /// Put `text` before everything else.
    pub(in crate::document) fn write(document: &mut Document, text: &str) {
        let range = TextRange::new(0, 0).unwrap();
        let edits = [Edit { range, text }];
        document
            .apply(document.revision(), edits, &Cancellation::default())
            .unwrap();
    }

    #[track_caller]
    pub(in crate::document) fn saved(report: &SaveReport) {
        assert_eq!(report.outcome, SaveOutcome::Saved, "{:?}", report.error);
    }

    pub(in crate::document) fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().mode() & 0o7777
    }

    /// Linux counts what waits for the disk as memory of ede, and kills it when
    /// a limit is reached before the disk has taken enough.
    #[cfg(target_os = "linux")]
    #[test]
    fn little_of_a_fetched_file_waits_for_the_disk() {
        let Some(there) = There::new() else {
            return;
        };
        let text = b"some text here\n".repeat(2 << 20);
        let path = there.remote.write("large", &text);
        let fetched = there.fetch(&path).unwrap();
        let waiting = crate::test_support::unsynced(fetched.file.as_file()).unwrap_or(0);
        // The last piece is written before it is counted.
        assert!(waiting <= 9 << 20, "{waiting} bytes wait");
        assert_eq!(fs::read(fetched.file.path()).unwrap(), text);
        // The rest counts for the document.
        let left = fetched.unsynced;
        assert!((1..8 << 20).contains(&left), "{left} bytes");
        let options = OpenOptions {
            working_directory: Some(there.work.path().to_owned()),
            ..OpenOptions::default()
        };
        let resources = Resources::new(&options.limits).unwrap();
        let cancel = Cancellation::default();
        Document::open_fetched(fetched, options, resources.clone(), &cancel, |_| {}).unwrap();
        assert_eq!(resources.left.lock().unwrap()[0].1, left);
    }

    /// The bytes that are in the file and in the document stay what they were,
    /// but for the edit.
    #[test]
    fn a_file_comes_and_goes_with_every_byte() {
        let Some(there) = There::new() else {
            return;
        };
        let line = "0123456789 a line of text\n";
        let long = line.repeat(64 * 1024 / line.len() + 1);
        let texts = [
            String::new(),
            "x".into(),
            long[..65_535].into(),
            long[..65_536].into(),
            long[..65_537].into(),
            "\u{feff}with a mark\r\nand Windows' line ends\r\n".into(),
            "\u{feff}".into(),
            line.repeat(3_000_000 / line.len()),
        ];
        for text in texts {
            let path = there.remote.write("file", text.as_bytes());
            fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
            let mut document = there.open("file");
            assert!(!document.is_dirty());
            assert_eq!(document.path(), Some(&*path));
            saved(&there.save(&mut document));
            assert!(there.read("file") == text.as_bytes());

            write(&mut document, "new ");
            saved(&there.save(&mut document));
            assert!(!document.is_dirty());
            let (mark, rest) = match text.strip_prefix('\u{feff}') {
                Some(rest) => ("\u{feff}", rest),
                None => ("", &*text),
            };
            assert!(there.read("file") == format!("{mark}new {rest}").as_bytes());
            assert_eq!(mode(&path), 0o640);
            assert_eq!(there.remote.names(), ["file"]);
            drop(document);
        }
        assert!(there.is_work_empty());
    }

    /// Two saves in a row, and one after an undo, compare with what was saved
    /// last.
    #[test]
    fn a_save_is_the_start_of_the_next() {
        let Some(there) = There::new() else {
            return;
        };
        there.remote.write("file", b"text");
        let mut document = there.open("file");
        for (at, expected) in ["1text", "21text", "321text"].iter().enumerate() {
            write(&mut document, &(at + 1).to_string());
            saved(&there.save(&mut document));
            assert_eq!(there.read("file"), expected.as_bytes());
        }
        document.undo(document.revision()).unwrap();
        assert!(document.is_dirty());
        document.compact(&Cancellation::default()).unwrap();
        saved(&there.save(&mut document));
        assert_eq!(there.read("file"), b"21text");
    }

    #[test]
    fn only_a_text_that_can_be_read_opens() {
        let Some(there) = There::new() else {
            return;
        };
        fs::create_dir(there.remote.path("folder")).unwrap();
        there.remote.write("binary", b"a\0b");
        there
            .remote
            .write("late", &[&*vec![b'x'; 200_000], b"\0"].concat());
        let denied = there.remote.write("denied", b"text");
        fs::set_permissions(&denied, fs::Permissions::from_mode(0o000)).unwrap();
        let fifo = there.remote.path("fifo");
        nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
        let mut expected = vec![
            ("missing", "No such file"),
            ("folder", "Cannot open this file type"),
            ("fifo", "Cannot open this file type"),
            ("binary", "Cannot open binary file"),
            ("late", "Cannot open binary file"),
        ];
        // The administrator can read everything.
        if !nix::unistd::getuid().is_root() {
            expected.push(("denied", "Permission denied"));
        }
        for (name, text) in expected {
            let error = there.open_path(&there.remote.path(name)).err().unwrap();
            assert_eq!(error.to_string(), text, "{name}");
        }
        assert!(there.is_work_empty());
    }

    /// What another program did to the file between the open and the save. The
    /// save leaves it as it is then.
    #[test]
    fn a_file_that_changed_is_a_conflict() {
        let Some(there) = There::new() else {
            return;
        };
        let path = there.remote.path("file");
        let set_time = |time: &str| {
            let done = Command::new("touch")
                .args(["-t", time])
                .arg(&path)
                .status()
                .unwrap();
            assert!(done.success());
        };
        type Change<'a> = &'a dyn Fn();
        let changes: [(&str, Change, Option<&[u8]>); 7] = [
            (
                "text",
                &|| fs::write(&path, "other text").unwrap(),
                Some(b"other text"),
            ),
            (
                "text of the same size, at another time",
                &|| fs::write(&path, "abcd").unwrap(),
                Some(b"abcd"),
            ),
            (
                "text of the same size, at the same time",
                &|| {
                    fs::write(&path, "abcd").unwrap();
                    set_time("202501010000.00");
                },
                Some(b"abcd"),
            ),
            ("the time", &|| set_time("202501010000.01"), Some(b"text")),
            (
                "the permissions",
                &|| fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap(),
                Some(b"text"),
            ),
            ("removed", &|| fs::remove_file(&path).unwrap(), None),
            (
                "a folder",
                &|| {
                    fs::remove_file(&path).unwrap();
                    fs::create_dir(&path).unwrap();
                },
                None,
            ),
        ];
        for (what, change, left) in changes {
            let _ = fs::remove_dir(&path);
            fs::write(&path, "text").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            set_time("202501010000.00");
            let mut document = there.open("file");
            write(&mut document, "new ");
            change();
            let report = there.save(&mut document);
            assert_eq!(report.outcome, SaveOutcome::NotCommitted, "{what}");
            assert!(matches!(report.error, Some(Error::SaveConflict)), "{what}");
            assert_eq!(fs::read(&path).ok().as_deref(), left, "{what}");
            assert!(document.is_dirty(), "{what}");
        }
    }

    pub(in crate::document) const SAVING: [Step; 12] = [
        Step::Same,
        Step::Faithful,
        Step::Room,
        Step::Create,
        Step::Private,
        Step::Write,
        Step::Permissions,
        Step::Sync,
        Step::SameAgain,
        Step::Swap,
        Step::Confirm,
        // There is no such step in a save.
        Step::Look,
    ];

    /// The new file of a save that is not over yet.
    pub(in crate::document) fn unfinished(folder: &Path) -> PathBuf {
        let mut names = fs::read_dir(folder).unwrap().map(|name| name.unwrap());
        let new = names.find(|name| name.file_name().to_string_lossy().starts_with(".ede-save-"));
        new.expect("a new file").path()
    }

    impl There {
        /// Open a file with `text`, put `new ` before it, and do `act` when a
        /// save comes to the step `at`. It gets the folder.
        fn edited(
            &self,
            text: &str,
            at: Step,
            act: impl Fn(&Path) + Send + Sync + 'static,
        ) -> Document {
            let path = self.remote.path("file");
            if !path.exists() {
                self.remote.write("file", text.as_bytes());
            }
            let mut document = self.open("file");
            write(&mut document, "new ");
            let folder = path.parent().unwrap().to_owned();
            self.remote.files().at_each_step(move |step| {
                if step == at {
                    act(&folder);
                }
                Ok(())
            });
            document
        }
    }

    /// The connection can end at every step. The file on the server is always
    /// the old or the new one, and nothing stays there after the next login.
    #[test]
    fn a_save_can_be_cut_at_every_step() {
        let Some(mut there) = There::new() else {
            return;
        };
        let text = "a line of text\n".repeat(20_000);
        for at in SAVING {
            let path = there.remote.write("file", text.as_bytes());
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            let mut document = there.open("file");
            write(&mut document, "new ");
            let files = there.remote.files();
            let cut = files.clone();
            files.at_each_step(move |step| {
                if step == at {
                    cut.cut();
                }
                Ok(())
            });
            let report = there.save(&mut document);
            let new = format!("new {text}");
            let is_saved = at == Step::Look;
            let is_new = is_saved || at == Step::Confirm;
            let expected = if is_new { &new } else { &text };
            assert!(there.read("file") == expected.as_bytes(), "{at:?}");
            assert_eq!(mode(&path), 0o644, "{at:?}");
            assert_eq!(document.is_dirty(), !is_saved, "{at:?}");
            assert_eq!(
                report.outcome,
                match at {
                    Step::Look => SaveOutcome::Saved,
                    // Not known, although it did not happen here.
                    Step::Swap | Step::Confirm => SaveOutcome::CommittedDurabilityUncertain,
                    _ => SaveOutcome::NotCommitted,
                },
                "{at:?}"
            );
            let left = there.remote.names().len() - 1;
            let is_there = matches!(
                at,
                Step::Private
                    | Step::Write
                    | Step::Permissions
                    | Step::Sync
                    | Step::SameAgain
                    | Step::Swap
            );
            assert_eq!(left, usize::from(is_there), "{at:?}");

            // The next login cleans up, before the Tab does anything.
            there.remote.connect_again();
            assert_eq!(there.remote.names(), ["file"], "{at:?}");
            let number = || fs::metadata(&path).unwrap().ino();
            let before = number();
            let report = if report.outcome == SaveOutcome::CommittedDurabilityUncertain {
                there.save_again(&mut document)
            } else {
                there.save(&mut document)
            };
            saved(&report);
            assert!(!document.is_dirty(), "{at:?}");
            assert!(there.read("file") == new.as_bytes(), "{at:?}");
            // What had arrived is not written a second time.
            assert_eq!(number() == before, at == Step::Confirm, "{at:?}");
            assert_eq!(there.remote.names(), ["file"], "{at:?}");
            // The file is the one that the next save expects.
            write(&mut document, "more ");
            saved(&there.save(&mut document));
        }
    }

    /// C9: a save whose last step had no answer looks at the server's file
    /// first. There is the text, or the old one, or that of somebody else.
    #[test]
    fn a_save_that_was_cut_off_finds_out_what_became_of_it() {
        let Some(mut there) = There::new() else {
            return;
        };
        for has_arrived in [true, false] {
            for (theirs, is_conflict) in [(None, false), (Some("theirs\n"), true)] {
                for is_new_name in [false, true] {
                    let path = there.remote.write("file", b"text\n");
                    let mut document = there.open("file");
                    write(&mut document, "new ");
                    let other = there.remote.path("other");
                    let path = if is_new_name { &other } else { &path };
                    let target = || match is_new_name {
                        true => SaveTarget::New(other.clone()),
                        false => SaveTarget::Current,
                    };
                    let what = format!("{has_arrived} {theirs:?} {is_new_name}");
                    let at = [Step::Swap, Step::Confirm][usize::from(has_arrived)];
                    let files = there.remote.files();
                    let cut = files.clone();
                    files.at_each_step(move |step| {
                        if step == at {
                            cut.cut();
                        }
                        Ok(())
                    });
                    let report = there.save_as(&mut document, target(), false);
                    let uncertain = SaveOutcome::CommittedDurabilityUncertain;
                    assert_eq!(report.outcome, uncertain, "{what}");
                    if let Some(theirs) = theirs {
                        fs::write(path, theirs).unwrap();
                    }
                    // A connection that ends again before the look changes
                    // nothing.
                    there.remote.connect_again();
                    let files = there.remote.files();
                    let cut = files.clone();
                    files.at_each_step(move |step| {
                        if step == Step::Arrived {
                            cut.cut();
                        }
                        Ok(())
                    });
                    let report = there.save_as(&mut document, target(), true);
                    assert_eq!(report.outcome, uncertain, "{what}");
                    there.remote.connect_again();
                    let report = there.save_as(&mut document, target(), true);
                    if is_conflict {
                        assert_eq!(report.outcome, SaveOutcome::NotCommitted, "{what}");
                        assert!(document.is_dirty());
                        assert_eq!(fs::read(path).unwrap(), theirs.unwrap().as_bytes());
                    } else {
                        saved(&report);
                        assert!(!document.is_dirty(), "{what}");
                        assert_eq!(fs::read(path).unwrap(), b"new text\n", "{what}");
                    }
                    let mut names = vec!["file"];
                    names.extend(other.exists().then_some("other"));
                    assert_eq!(there.remote.names(), names, "{what}");
                    let _ = fs::remove_file(&other);
                }
            }
        }
    }

    /// The look at the server's file costs nothing that a user would notice, and
    /// what it finds has to stay the same meanwhile.
    #[test]
    fn a_file_that_changes_during_the_look_is_a_conflict() {
        let Some(there) = There::new() else {
            return;
        };
        there.remote.write("file", b"text\n");
        let mut document = there.open("file");
        write(&mut document, "new ");
        // Longer than the text: the first look has to notice it.
        there.remote.write("file", b"new text\nand more\n");
        let report = there.save_again(&mut document);
        assert_eq!(report.outcome, SaveOutcome::NotCommitted);
        assert!(matches!(report.error, Some(Error::SaveConflict)));
        assert_eq!(there.read("file"), b"new text\nand more\n");
        // Somebody adds to it while its text is compared.
        let path = there.remote.write("file", b"new text\n");
        let files = there.remote.files();
        files.at_each_step(move |step| {
            if step == Step::LookAgain {
                fs::write(&path, b"new text\nand more\n").unwrap();
            }
            Ok(())
        });
        let report = there.save_again(&mut document);
        assert_eq!(report.outcome, SaveOutcome::NotCommitted);
        assert!(matches!(report.error, Some(Error::SaveConflict)));
        assert_eq!(there.read("file"), b"new text\nand more\n");
        files.at_each_step(|_| Ok(()));
        // The file is gone: the text of this save never arrived, or somebody
        // removed it.
        fs::remove_file(there.remote.path("file")).unwrap();
        let report = there.save_again(&mut document);
        assert!(matches!(report.error, Some(Error::SaveConflict)));
        assert_eq!(there.remote.names(), [""; 0]);
    }

    /// Whoever looks at the file finds the whole old or the whole new text, at
    /// any time.
    #[test]
    fn a_file_is_never_missing_during_a_save() {
        let Some(there) = There::new() else {
            return;
        };
        let line = "a line of text\n".repeat(2_000);
        let path = there.remote.write("file", line.as_bytes());
        let mut document = there.open("file");
        let is_over = AtomicBool::new(false);
        thread::scope(|scope| {
            let looks = scope.spawn(|| {
                let mut lengths = Vec::new();
                while !is_over.load(Ordering::Acquire) {
                    lengths.push(fs::metadata(&path).map(|file| file.len()).ok());
                }
                lengths
            });
            for _ in 0..40 {
                write(&mut document, "x");
                saved(&there.save(&mut document));
            }
            is_over.store(true, Ordering::Release);
            let lengths = looks.join().unwrap();
            assert!(lengths.len() > 1_000);
            assert!(lengths.is_sorted() && lengths[0].is_some(), "{lengths:?}");
        });
    }

    /// A server or a file system can give a new file other permissions than
    /// those that it was asked for. Nobody else ever sees a private text.
    #[test]
    fn a_private_text_stays_private() {
        fn open_to_all(folder: &Path) {
            let all = fs::Permissions::from_mode(0o666);
            fs::set_permissions(unfinished(folder), all).unwrap();
        }
        let Some(there) = There::new() else {
            return;
        };
        let path = there.remote.write("file", b"text");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut document = there.edited("", Step::Look, |_| {});
        let (folder, sees) = (path.parent().unwrap().to_owned(), seen.clone());
        there.remote.files().at_each_step(move |step| {
            match step {
                Step::Private => open_to_all(&folder),
                Step::Write => sees.lock().unwrap().push(mode(&unfinished(&folder))),
                _ => {}
            }
            Ok(())
        });
        saved(&there.save(&mut document));
        assert_eq!(*seen.lock().unwrap(), [0o600]);
        assert_eq!(mode(&path), 0o600);

        // Where permissions can not be changed.
        let options = "Subsystem sftp internal-sftp -P fsetstat\n";
        let Some(there) = There::with(options) else {
            return;
        };
        let path = there.remote.write("file", b"text");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let mut document = there.edited("", Step::Private, open_to_all);
        assert_eq!(
            there.refused(&mut document),
            "unable to keep the new file private"
        );
        assert_eq!(there.remote.names(), ["file"]);
        // Then the permissions of the file can not be kept either, unless they
        // are what a new file has.
        let mut document = there.edited("", Step::Look, |_| {});
        assert_eq!(
            there.refused(&mut document),
            "Save As required: unable to preserve ownership or permissions"
        );
        assert_eq!(there.read("file"), b"text");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
        let mut document = there.edited("", Step::Private, open_to_all);
        saved(&there.save(&mut document));
        assert_eq!(mode(&path), 0o666);
        // A new file where every file is open, as on a disk of Windows.
        let copy = SaveTarget::New(there.remote.path("copy"));
        saved(&there.save_to(&mut document, copy));
        assert_eq!(there.read("copy"), b"new text");
    }

    /// The folder can give each new file an access list, which starts to count
    /// with the permissions of the old file.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_new_file_takes_no_access_list_from_its_folder() {
        let Some(there) = There::new() else {
            return;
        };
        let path = there.remote.write("file", b"text");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let list = Command::new("setfacl")
            .args(["-d", "-m", "u:12345:r"])
            .arg(path.parent().unwrap())
            .status();
        if !list.is_ok_and(|list| list.success()) {
            assert!(std::env::var_os("CI").is_none(), "setfacl is missing");
            eprintln!("Skipped: no access lists here");
            return;
        }
        let mut document = there.edited("", Step::Write, |_| panic!("the text is written"));
        assert_eq!(
            there.refused(&mut document),
            "Save As required: the folder on web1 gives a new file an access list"
        );
        assert_eq!(there.read("file"), b"text");
        assert_eq!(there.remote.names(), ["file"]);
        // Without an answer ede does not say what it does not know.
        let mut document = there.edited("", Step::Private, |folder| {
            fs::remove_file(unfinished(folder)).unwrap();
        });
        assert_eq!(
            there.refused(&mut document),
            "Save As required: unable to check hard links and ACLs on web1"
        );
        // It does not count for a file that only the user can read.
        there.remote.files().at_each_step(|_| Ok(()));
        let copy = SaveTarget::New(there.remote.path("copy"));
        saved(&there.save_to(&mut document, copy));
        assert_eq!(mode(&there.remote.path("copy")), 0o600);
    }

    /// A login that is slow to run its first command, which a search has not waited for,
    /// and the `ls` of BusyBox, which shows no access lists. A save drops none there
    /// either, and takes none from the folder: both would change who can read the file.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_access_list_counts_on_a_slow_login_and_with_busybox() {
        use crate::ssh::command::{Allowed, tests::LIMITS};
        let busybox = "case $1 in --help) echo 'BusyBox v1.36.1' >&2; exit 1;; esac\n\
            /bin/ls \"$@\" | sed 's/^\\(..........\\)+/\\1 /'";
        for (program, script) in [("sh", "sleep 0.5; exec /bin/sh"), ("ls", busybox)] {
            let Some(there) = Remote::with_programs().map(There::on) else {
                return;
            };
            there.remote.program(program, script);
            if program == "sh" {
                LIMITS.set(Some((Duration::from_millis(100), Duration::from_secs(60))));
                let allowed = there.remote.connection.commands().are_allowed();
                assert_eq!(allowed, Some(Allowed::NoAnswer));
            }
            let path = there.remote.write("file", b"text");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let set = |arguments: &[&str], path: &Path| {
                let made = Command::new("setfacl").args(arguments).arg(path).status();
                made.is_ok_and(|made| made.success())
            };
            // Nobody else in the group of the file can read it.
            if !set(&["-m", "u:12345:r"], &path) {
                assert!(std::env::var_os("CI").is_none(), "setfacl is missing");
                eprintln!("Skipped: no access lists here");
                return;
            }
            assert_eq!(mode(&path), 0o640, "what file transfer says");
            let mut document = there.open("file");
            write(&mut document, "new ");
            assert_eq!(
                there.refused(&mut document),
                "Save As required: extended attributes, ACLs or filesystem flags",
                "{program}"
            );
            assert!(set(&["-b"], &path));
            fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
            assert!(set(&["-d", "-m", "u:12345:r"], path.parent().unwrap()));
            let mut document = there.open("file");
            write(&mut document, "new ");
            assert_eq!(
                there.refused(&mut document),
                "Save As required: the folder on web1 gives a new file an access list",
                "{program}"
            );
            assert_eq!(there.read("file"), b"text");
            assert!(set(&["-k"], path.parent().unwrap()));
            saved(&there.save(&mut document));
            LIMITS.set(None);
        }
    }

    /// The owner and the group are those of the old file. Only an administrator
    /// can give a file away.
    #[test]
    fn a_file_keeps_its_owner_and_group() {
        let Some(there) = There::new() else {
            return;
        };
        if !nix::unistd::geteuid().is_root() {
            eprintln!("Skipped: only an administrator can give a file away");
            return;
        }
        let path = there.remote.write("file", b"text");
        std::os::unix::fs::chown(&path, Some(12345), Some(54321)).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let mut document = there.edited("", Step::Look, |_| {});
        saved(&there.save(&mut document));
        let file = fs::metadata(&path).unwrap();
        assert_eq!((file.uid(), file.gid()), (12345, 54321));
        assert_eq!(mode(&path), 0o640);
        assert_eq!(there.read("file"), b"new text");
    }

    /// Something is wrong with the new file before the swap: the old one stays.
    #[test]
    fn a_new_file_that_lost_a_part_does_not_replace_anything() {
        let Some(there) = There::new() else {
            return;
        };
        let mut document = there.edited("text", Step::Permissions, |folder| {
            let new = File::options().write(true).open(unfinished(folder));
            new.unwrap().set_len(3).unwrap();
        });
        assert_eq!(
            there.refused(&mut document),
            "web1 did not keep the whole text"
        );
        assert_eq!(there.read("file"), b"text");
        assert_eq!(there.remote.names(), ["file"]);
    }

    /// Another program writes the file in the second in which it was written
    /// before, as many bytes. Its attributes are what they were.
    #[test]
    fn a_change_that_leaves_no_sign_is_a_conflict() {
        let Some(there) = There::new() else {
            return;
        };
        let mut document = there.edited("text", Step::SameAgain, |folder| {
            let path = folder.join("file");
            let time = fs::metadata(&path).unwrap().modified().unwrap();
            fs::write(&path, "tent").unwrap();
            let file = File::options().write(true).open(&path).unwrap();
            file.set_modified(time).unwrap();
        });
        let report = there.save(&mut document);
        assert_eq!(report.outcome, SaveOutcome::NotCommitted);
        assert!(matches!(report.error, Some(Error::SaveConflict)));
        assert_eq!(there.read("file"), b"tent");
        assert_eq!(there.remote.names(), ["file"]);
    }

    /// What the last look finds is what was written, or the save is uncertain.
    /// A time alone says nothing.
    #[test]
    fn the_last_look_tells_what_is_there() {
        type Act = fn(&Path);
        let acts: [(Act, bool); 4] = [
            (|path| fs::write(path, "other").unwrap(), false),
            (
                |path| {
                    let mode = fs::Permissions::from_mode(0o604);
                    fs::set_permissions(path, mode).unwrap();
                },
                false,
            ),
            (
                |path| {
                    fs::write(path, "new tent").unwrap();
                    set_time(path);
                },
                false,
            ),
            (|path| set_time(path), true),
        ];
        fn set_time(path: &Path) {
            let file = File::options().write(true).open(path).unwrap();
            let time = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000);
            file.set_modified(time).unwrap();
        }
        for (at, (act, is_saved)) in acts.into_iter().enumerate() {
            let Some(there) = There::new() else {
                return;
            };
            let mut document = there.edited("text", Step::Confirm, move |folder| {
                act(&folder.join("file"));
            });
            let report = there.save(&mut document);
            let expected = if is_saved {
                SaveOutcome::Saved
            } else {
                SaveOutcome::CommittedDurabilityUncertain
            };
            assert_eq!(report.outcome, expected, "{at}: {:?}", report.error);
            assert_eq!(document.is_dirty(), !is_saved, "{at}");
        }
    }

    /// The server stops answering at the swap. Who gives the save up then waits
    /// for some seconds, and not for as long as the connection waits.
    #[test]
    fn a_save_that_is_given_up_ends_in_the_swap() {
        let process = "echo $$ >../process;";
        let Some(there) = Remote::with_home(process).map(There::on) else {
            return;
        };
        let cancel = Cancellation::default();
        let gives_up = cancel.clone();
        let mut document = there.edited("text", Step::Swap, move |folder| {
            let process = fs::read_to_string(folder.join("../process")).unwrap();
            stop(&process);
            gives_up.cancel();
        });
        fn stop(process: &str) {
            let process = nix::unistd::Pid::from_raw(process.trim().parse().unwrap());
            nix::sys::signal::kill(process, nix::sys::signal::Signal::SIGSTOP).unwrap();
        }
        let snapshot = document.snapshot().unwrap();
        let task = document.prepare_save(&snapshot, SaveTarget::Current);
        let files = there.remote.files();
        let task = task
            .unwrap()
            .on_server(Some(files.clone()), Earlier::Nothing);
        let began = Instant::now();
        let done = task.run(&cancel, Some(there.profile.path()));
        assert!(began.elapsed() >= GIVEN_UP);
        assert!(began.elapsed() < GIVEN_UP * 4, "{:?}", began.elapsed());
        let report = document.finish_save(done);
        assert_eq!(report.outcome, SaveOutcome::CommittedDurabilityUncertain);
        assert!(matches!(report.error, Some(Error::Disconnected)));
        // What waited in the server's pipe is carried out when it goes on, or
        // it is not. No other save waits for that: the lock is free.
        let lock = crate::recovery::open_server_save_lock(there.profile.path()).unwrap();
        lock.try_lock().unwrap();
        // The connection has ended with it.
        let late = Instant::now() + Duration::from_secs(3);
        let ended = files.look(&there.remote.path("file"), &|| Instant::now() > late);
        assert!(matches!(ended, Err(files::Error::Gone)));
        let process = fs::read_to_string(there.remote.path("../process")).unwrap();
        let process = nix::unistd::Pid::from_raw(process.trim().parse().unwrap());
        nix::sys::signal::kill(process, nix::sys::signal::Signal::SIGKILL).unwrap();
        assert_eq!(there.read("file"), b"text");
    }

    /// The server swapped the files, and the answer was lost.
    #[test]
    fn a_swap_without_an_answer_is_uncertain() {
        let Some(mut there) = There::new() else {
            return;
        };
        let path = there.remote.write("file", b"text");
        let folder = path.parent().unwrap().to_owned();
        let mut document = there.open("file");
        write(&mut document, "new ");
        let files = there.remote.files();
        let cut = files.clone();
        files.at_each_step(move |step| {
            if step == Step::Swap {
                fs::rename(unfinished(&folder), folder.join("file")).unwrap();
                cut.cut();
            }
            Ok(())
        });
        let report = there.save(&mut document);
        assert_eq!(report.outcome, SaveOutcome::CommittedDurabilityUncertain);
        assert!(document.is_dirty());
        there.remote.connect_again();
        assert_eq!(there.read("file"), b"new text");
        assert_eq!(there.remote.names(), ["file"]);
    }

    /// A step can also fail while the connection stays. Then nothing is left
    /// at once.
    #[test]
    fn a_save_that_fails_leaves_nothing() {
        let Some(there) = There::new() else {
            return;
        };
        for at in &SAVING[..10] {
            there.remote.write("file", b"text");
            let mut document = there.open("file");
            write(&mut document, "new ");
            let at = *at;
            there.remote.files().at_each_step(move |step| {
                if step == at {
                    return Err(files::Error::Refused("no".into()));
                }
                Ok(())
            });
            assert_eq!(there.refused(&mut document), "no", "{at:?}");
            assert_eq!(there.read("file"), b"text");
            assert_eq!(there.remote.names(), ["file"], "{at:?}");
        }
    }

    #[test]
    fn an_open_can_be_cut_at_every_step() {
        let Some(mut there) = There::new() else {
            return;
        };
        let path = there.remote.write("file", &[b'x'; 300_000]);
        for at in [Step::Look, Step::Read, Step::LookAgain] {
            let files = there.remote.files();
            let cut = files.clone();
            files.at_each_step(move |step| {
                if step == at {
                    cut.cut();
                }
                Ok(())
            });
            let error = there.open_path(&path).err().unwrap();
            assert!(matches!(error, Error::Disconnected), "{at:?}: {error}");
            assert!(there.is_work_empty(), "{at:?}");
            there.remote.connect_again();
        }
    }

    /// One change while it is read gives the new text; one more, no text.
    #[test]
    fn a_file_that_changes_while_it_is_read_is_read_again() {
        let Some(there) = There::new() else {
            return;
        };
        let path = there.remote.write("file", b"text");
        for (changes, opens) in [(1, true), (2, false)] {
            for at in [Step::Read, Step::LookAgain] {
                let left = AtomicUsize::new(changes);
                let changed = path.clone();
                there.remote.files().at_each_step(move |step| {
                    let left = &left;
                    if step == at && left.load(Ordering::Acquire) > 0 {
                        left.fetch_sub(1, Ordering::AcqRel);
                        let mut text = fs::read(&changed).unwrap();
                        text.extend(b" more");
                        fs::write(&changed, text).unwrap();
                    }
                    Ok(())
                });
                let result = there.open_path(&path);
                match result {
                    Ok(document) => {
                        assert!(opens, "{at:?}");
                        let snapshot = document.snapshot().unwrap();
                        let window = snapshot.read_window(ByteOffset(0), 1000).unwrap();
                        assert_eq!(window.text().as_bytes(), there.read("file"));
                    }
                    Err(error) => {
                        assert!(!opens, "{at:?}");
                        let text = "the file kept changing while it was read";
                        assert_eq!(error.to_string(), text);
                    }
                }
                assert!(there.is_work_empty());
            }
        }
    }

    #[test]
    fn a_file_that_would_lose_something_is_not_replaced() {
        for (options, has_commands) in [
            ("Subsystem sftp internal-sftp\n", true),
            (FILE_TRANSFER_ONLY, false),
        ] {
            let Some(there) = There::with(options) else {
                return;
            };
            let path = there.remote.path("file");
            let open = || {
                fs::write(&path, "text").unwrap();
                let mut document = there.open("file");
                write(&mut document, "new ");
                document
            };
            let mut document = open();
            fs::hard_link(&path, there.remote.path("other")).unwrap();
            assert_eq!(
                there.refused(&mut document),
                "Save As required: multiple hard links"
            );
            fs::remove_file(there.remote.path("other")).unwrap();
            let mut document = open();
            for special in [0o4755, 0o2755, 0o6755] {
                // A write by somebody else than the administrator takes it away.
                fs::set_permissions(&path, fs::Permissions::from_mode(special)).unwrap();
                assert_eq!(mode(&path), special);
                let mut document = there.open("file");
                write(&mut document, "new ");
                assert_eq!(
                    there.refused(&mut document),
                    "Save As required: special permissions or flags"
                );
            }
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(there.read("file"), b"text");
            let _ = there.save(&mut document);

            let mut document = open();
            if cfg!(target_os = "linux") {
                let list = Command::new("setfacl")
                    .args(["-m", "u:12345:r"])
                    .arg(&path)
                    .status();
                if !list.is_ok_and(|list| list.success()) {
                    assert!(std::env::var_os("CI").is_none(), "setfacl is missing");
                    eprintln!("Skipped: no access lists here");
                    continue;
                }
                document = there.open("file");
                write(&mut document, "new ");
            }
            if has_commands && cfg!(target_os = "linux") {
                assert_eq!(
                    there.refused(&mut document),
                    "Save As required: extended attributes, ACLs or filesystem flags"
                );
                assert_eq!(there.read("file"), b"text");
            } else {
                // Nothing shows the list there, so it is dropped. What file transfer
                // gives as the rights of the group is the most that the list allows.
                let before = mode(&path);
                saved(&there.save(&mut document));
                assert_eq!(mode(&path), before);
            }
        }
    }

    #[test]
    fn no_clear_answer_about_a_file_refuses_the_save() {
        let remote = Remote::with_ls("echo nothing");
        let Some(there) = remote.map(There::on) else {
            return;
        };
        there.remote.write("file", b"text");
        let mut document = there.open("file");
        write(&mut document, "new ");
        assert_eq!(
            there.refused(&mut document),
            "Save As required: unable to check hard links and ACLs on web1"
        );
        assert_eq!(there.remote.names(), ["file"]);
    }

    /// An attribute that is no access list does not stop a save, which loses
    /// it.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_extended_attribute_is_not_looked_at() {
        let Some(there) = There::new() else {
            return;
        };
        let path = there.remote.write("file", b"text");
        let set = Command::new("setfattr")
            .args(["-n", "user.one", "-v", "x"])
            .arg(&path)
            .status();
        if !set.is_ok_and(|set| set.success()) {
            eprintln!("Skipped: no extended attributes here");
            return;
        }
        let mut document = there.open("file");
        write(&mut document, "new ");
        saved(&there.save(&mut document));
        assert_eq!(there.read("file"), b"new text");
    }

    #[test]
    fn a_link_stays_and_a_link_that_moved_is_a_conflict() {
        let Some(there) = There::new() else {
            return;
        };
        there.remote.write("one", b"one");
        let link = there.remote.path("link");
        let point_to = |name: &str| {
            let _ = fs::remove_file(there.remote.path("link"));
            symlink(name, there.remote.path("link")).unwrap();
        };
        point_to("one");
        let mut document = there.open_path(&link).unwrap();
        write(&mut document, "new ");
        saved(&there.save(&mut document));
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(there.read("one"), b"new one");
        assert_eq!(document.path(), Some(&*link));

        // The link leads to another file, which looks the same.
        write(&mut document, "more ");
        there.remote.write("two", b"new one");
        let time = fs::metadata(there.remote.path("one")).unwrap().modified();
        let two = File::options().write(true).open(there.remote.path("two"));
        two.unwrap().set_modified(time.unwrap()).unwrap();
        point_to("two");
        let report = there.save(&mut document);
        assert!(matches!(report.error, Some(Error::SaveConflict)));

        // It moves after the first look. The file stays as it was.
        point_to("one");
        let other = link.clone();
        there.remote.files().at_each_step(move |step| {
            if step == Step::SameAgain {
                fs::remove_file(&other).unwrap();
                symlink("two", &other).unwrap();
            }
            Ok(())
        });
        let report = there.save(&mut document);
        assert!(matches!(report.error, Some(Error::SaveConflict)));
        assert_eq!(there.read("one"), b"new one");
        assert_eq!(there.read("two"), b"new one");
        assert_eq!(there.remote.names(), ["link", "one", "two"]);
    }

    /// While the connection was gone, the link got another target, which has the
    /// text of the save. The file that the user edits does not have it.
    #[test]
    fn a_link_that_moved_does_not_end_a_save_that_was_cut_off() {
        let Some(mut there) = There::new() else {
            return;
        };
        fs::create_dir(there.remote.path("a")).unwrap();
        fs::create_dir(there.remote.path("b")).unwrap();
        // The file is a link, or it is in a folder that is one.
        for (link, name, [from, to]) in [
            ("link", "link", ["a/file", "b/file"]),
            ("folder", "folder/file", ["a", "b"]),
        ] {
            let point_to = |there: &There, target: &str| {
                let _ = fs::remove_file(there.remote.path(link));
                symlink(target, there.remote.path(link)).unwrap();
            };
            // A text that arrived is found through the link, and through a folder
            // that was renamed since.
            for (has_arrived, now, is_saved) in
                [(false, to, false), (true, to, false), (true, from, true)]
            {
                there.remote.write("a/file", b"text");
                there.remote.write("b/file", b"new text");
                point_to(&there, from);
                let mut document = there.open(name);
                write(&mut document, "new ");
                let at = [Step::Swap, Step::Confirm][usize::from(has_arrived)];
                let files = there.remote.files();
                let cut = files.clone();
                files.at_each_step(move |step| {
                    if step == at {
                        cut.cut();
                    }
                    Ok(())
                });
                let report = there.save(&mut document);
                let uncertain = SaveOutcome::CommittedDurabilityUncertain;
                assert_eq!(report.outcome, uncertain);
                point_to(&there, now);
                there.remote.connect_again();
                let steps = there.steps();
                let report = there.save_again(&mut document);
                assert_eq!(document.is_dirty(), !is_saved);
                if is_saved {
                    saved(&report);
                } else {
                    assert_eq!(report.outcome, SaveOutcome::NotCommitted);
                    assert!(matches!(report.error, Some(Error::SaveConflict)));
                    // The user hears of it at once.
                    assert_eq!(*steps.lock().unwrap(), [Step::Arrived, Step::Watch]);
                }
                let text: &[u8] = if has_arrived { b"new text" } else { b"text" };
                assert_eq!(there.read("a/file"), text);
                assert_eq!(there.read("b/file"), b"new text");
            }
        }
    }

    /// The same after a rename of the folder in ede, which the document knows of.
    #[test]
    fn a_save_that_was_cut_off_is_found_after_a_rename() {
        let Some(mut there) = There::new() else {
            return;
        };
        fs::create_dir(there.remote.path("real")).unwrap();
        symlink("real", there.remote.path("link")).unwrap();
        for through in ["real", "link"] {
            let path = |name: &str| there.remote.path(through).join(name);
            let (old, new) = (path("old"), path("new"));
            fs::create_dir(&old).unwrap();
            fs::write(old.join("file"), "text").unwrap();
            let mut document = there.open_path(&old.join("file")).unwrap();
            write(&mut document, "new ");
            let files = there.remote.files();
            let cut = files.clone();
            files.at_each_step(move |step| {
                if step == Step::Confirm {
                    cut.cut();
                }
                Ok(())
            });
            let uncertain = SaveOutcome::CommittedDurabilityUncertain;
            assert_eq!(there.save(&mut document).outcome, uncertain);
            fs::rename(&old, &new).unwrap();
            document.retarget(&old, &new);
            there.remote.connect_again();
            saved(&there.save_again(&mut document));
            assert!(!document.is_dirty());
            assert_eq!(document.path(), Some(&*new.join("file")));
            fs::remove_dir_all(new).unwrap();
        }
    }

    /// After a rename in ede only the text can tell where the file is now. The first try
    /// of a save finds that out, and the next one goes by it.
    #[test]
    fn a_link_that_moved_after_a_rename_does_not_end_a_save() {
        let Some(mut there) = There::new() else {
            return;
        };
        fs::create_dir(there.remote.path("a")).unwrap();
        fs::create_dir(there.remote.path("b")).unwrap();
        let link = there.remote.path("link");
        let point_to = |target: &str| {
            let _ = fs::remove_file(&link);
            symlink(target, &link).unwrap();
        };
        for (at, to, is_saved) in [
            (Step::Swap, "b", false),
            (Step::Confirm, "b", false),
            (Step::Swap, "a", true),
            (Step::Confirm, "a", true),
        ] {
            there.remote.write("a/old", b"text");
            there.remote.write("b/file", b"new text");
            point_to("a");
            let mut document = there.open("link/old");
            fs::rename(link.join("old"), link.join("file")).unwrap();
            document.retarget(&link.join("old"), &link.join("file"));
            write(&mut document, "new ");
            let files = there.remote.files();
            let cut = files.clone();
            files.at_each_step(move |step| {
                if step == at {
                    cut.cut();
                }
                Ok(())
            });
            let uncertain = SaveOutcome::CommittedDurabilityUncertain;
            assert_eq!(there.save(&mut document).outcome, uncertain);
            point_to(to);
            there.remote.connect_again();
            let report = there.save_again(&mut document);
            assert_eq!(document.is_dirty(), !is_saved, "{at:?} {to}");
            if is_saved {
                saved(&report);
            } else {
                assert_eq!(report.outcome, SaveOutcome::NotCommitted);
                assert!(matches!(report.error, Some(Error::SaveConflict)));
            }
            let is_new = is_saved || at == Step::Confirm;
            let text: &[u8] = if is_new { b"new text" } else { b"text" };
            assert_eq!(there.read("a/file"), text, "{at:?} {to}");
        }
    }

    /// The text that a Save As writes is noted until it is known what became of it, and
    /// its next try finds that out. Without an end, a backup would go on to say that the
    /// file can have this text.
    #[test]
    fn the_next_try_of_a_save_as_ends_its_note() {
        let Some(mut there) = There::new() else {
            return;
        };
        there.remote.write("file", b"text");
        let mut document = there.open("file");
        write(&mut document, "new ");
        let snapshot = document.snapshot().unwrap();
        let path = there.remote.path("new");
        let save = |there: &There, document: &mut Document, was_cut| {
            let target = SaveTarget::New(path.clone());
            let task = document.prepare_save(&snapshot, target).unwrap();
            let files = Some(there.remote.files());
            let task = task.on_server(files, Earlier::of(was_cut, 0));
            let task = document.note_save_as(task);
            document.finish_save(task.run(&Cancellation::default(), None))
        };
        let writes = |document: &Document| {
            let unsaved = document.unsaved().unwrap();
            unsaved.unwrap().writing.is_some()
        };
        let files = there.remote.files();
        let cut = files.clone();
        files.at_each_step(move |step| {
            if step == Step::Swap {
                cut.cut();
            }
            Ok(())
        });
        let report = save(&there, &mut document, false);
        let uncertain = SaveOutcome::CommittedDurabilityUncertain;
        assert_eq!(report.outcome, uncertain);
        // Only another text than that of the document is of interest.
        write(&mut document, "more ");
        assert!(writes(&document));
        there.remote.write("new", b"theirs");
        there.remote.connect_again();
        let report = save(&there, &mut document, true);
        assert_eq!(report.outcome, SaveOutcome::NotCommitted);
        assert!(matches!(report.error, Some(Error::SaveConflict)));
        assert!(!writes(&document));
    }

    /// A save finds out where its file is after a rename. By the time that it says so, the
    /// file can have another name again.
    #[test]
    fn a_save_does_not_bring_an_older_name_back() {
        let Some(there) = There::new() else {
            return;
        };
        fs::create_dir(there.remote.path("real")).unwrap();
        symlink("real", there.remote.path("link")).unwrap();
        there.remote.write("real/one", b"text");
        let mut document = there.open("link/one");
        write(&mut document, "new ");
        let path = |name: &str| there.remote.path("link").join(name);
        let rename = |document: &mut Document, from: &str, to: &str| {
            fs::rename(path(from), path(to)).unwrap();
            document.retarget(&path(from), &path(to));
        };
        rename(&mut document, "one", "two");
        let snapshot = document.snapshot().unwrap();
        let task = document
            .prepare_save(&snapshot, SaveTarget::Current)
            .unwrap()
            .on_server(Some(there.remote.files()), Earlier::Nothing);
        there.remote.files().at_each_step(|step| match step {
            Step::Room => Err(files::Error::Refused("no room".into())),
            _ => Ok(()),
        });
        let done = task.run(&Cancellation::default(), None);
        rename(&mut document, "two", "three");
        let report = document.finish_save(done);
        assert_eq!(report.outcome, SaveOutcome::NotCommitted);
        there.remote.files().at_each_step(|_| Ok(()));
        saved(&there.save(&mut document));
        assert_eq!(there.read("real/three"), b"new text");
    }

    /// An export begins again when the network is gone, however often. When the server
    /// does not answer, it has the end of a save.
    #[test]
    fn an_export_is_not_tried_for_ever() {
        let Some(mut there) = There::new() else {
            return;
        };
        there.remote.write("file", b"text");
        let document = there.open("file");
        let snapshot = document.snapshot().unwrap();
        let path = there.remote.path("new");
        // Where each connection ends, and whether that is the network or the server.
        let (network, server) = (true, false);
        let twice = Some("web1 stopped answering twice");
        type End = (Step, bool);
        let cases: [(&[End], usize, Option<&str>); 6] = [
            (&[(Step::Write, network); 3], 4, None),
            (&[(Step::Write, server)], 2, None),
            (&[(Step::Write, server), (Step::Room, server)], 2, twice),
            // It is not there, and nobody tries once more to put it there.
            (&[(Step::Swap, server); 2], 3, twice),
            (&[(Step::Swap, server), (Step::Arrived, server)], 3, twice),
            // It is there, and that is looked for as long as it takes.
            (
                &[
                    (Step::Confirm, server),
                    (Step::Arrived, server),
                    (Step::Arrived, server),
                ],
                4,
                None,
            ),
        ];
        for (ends, expected, error) in cases {
            let mut connections = 0;
            let connect = || {
                there.remote.connect_again();
                let files = there.remote.files();
                if let Some((at, is_network)) = ends.get(connections).copied() {
                    let end = files.clone();
                    files.at_each_step(move |step| {
                        if step == at && is_network {
                            end.cut();
                        } else if step == at {
                            end.give_up();
                            while !end.are_gone() {
                                thread::sleep(Duration::from_millis(1));
                            }
                        }
                        Ok(())
                    });
                }
                connections += 1;
                Ok(files)
            };
            let cancel = Cancellation::default();
            let report = snapshot.export_to_server(&path, [None, None], connect, &cancel);
            assert_eq!(connections, expected, "{ends:?}");
            assert_eq!(
                report.error.map(|error| error.to_string()).as_deref(),
                error
            );
            there.remote.connect_again();
            if error.is_none() {
                assert_eq!(report.outcome, SaveOutcome::Saved, "{ends:?}");
                assert_eq!(there.read("new"), b"text");
                fs::remove_file(&path).unwrap();
            } else {
                assert_eq!(report.outcome, SaveOutcome::NotCommitted, "{ends:?}");
            }
            assert_eq!(there.remote.names(), ["file"], "{ends:?}");
        }
    }

    /// An export that had no answer to its last step is given up before ede has looked
    /// what became of it: while the server is away, or as soon as it is back.
    #[test]
    fn an_export_that_is_given_up_can_be_there() {
        let Some(mut there) = There::new() else {
            return;
        };
        there.remote.write("file", b"text");
        let snapshot = there.open("file").snapshot().unwrap();
        let path = there.remote.path("new");
        for at in [Step::Swap, Step::Confirm] {
            for is_back in [false, true] {
                let cancel = Cancellation::default();
                let mut is_cut = false;
                let connect = || {
                    there.remote.connect_again();
                    let files = there.remote.files();
                    if is_cut {
                        cancel.cancel();
                        return if is_back {
                            Ok(files)
                        } else {
                            Err(Error::Cancelled)
                        };
                    }
                    is_cut = true;
                    let end = files.clone();
                    files.at_each_step(move |step| {
                        if step == at {
                            end.cut();
                        }
                        Ok(())
                    });
                    Ok(files)
                };
                let report = snapshot.export_to_server(&path, [None, None], connect, &cancel);
                let case = format!("{at:?}, back {is_back}");
                let uncertain = SaveOutcome::CommittedDurabilityUncertain;
                assert_eq!(report.outcome, uncertain, "{case}");
                assert!(matches!(report.error, Some(Error::Cancelled)), "{case}");
                assert_eq!(path.exists(), at == Step::Confirm, "{case}");
                let _ = fs::remove_file(&path);
            }
        }
    }

    /// Save As through a folder that is a link: the text has to be where the user
    /// said, whenever the link changes.
    #[test]
    fn a_new_file_is_where_the_user_said() {
        let Some(there) = There::new() else {
            return;
        };
        fs::create_dir(there.remote.path("a")).unwrap();
        fs::create_dir(there.remote.path("b")).unwrap();
        let link = there.remote.path("link");
        let point_to = |link: &Path, target: &str| {
            let _ = fs::remove_file(link);
            symlink(target, link).unwrap();
        };
        there.remote.write("file", b"text");
        let mut document = there.open("file");
        write(&mut document, "new ");
        for (at, outcome) in [
            (Step::Write, SaveOutcome::NotCommitted),
            (Step::SameAgain, SaveOutcome::NotCommitted),
            // The file has its name already.
            (Step::Confirm, SaveOutcome::CommittedDurabilityUncertain),
        ] {
            point_to(&link, "a");
            let moved = link.clone();
            there.remote.files().at_each_step(move |step| {
                if step == at {
                    point_to(&moved, "b");
                }
                Ok(())
            });
            let new = link.join("new");
            let report = there.save_to(&mut document, SaveTarget::New(new.clone()));
            assert_eq!(report.outcome, outcome, "{at:?}");
            assert!(matches!(report.error, Some(Error::SaveConflict)), "{at:?}");
            assert!(document.is_dirty(), "{at:?}");
            assert_eq!(document.path(), Some(&*there.remote.path("file")));
            assert!(!new.exists(), "{at:?}");
            let left = fs::read_dir(there.remote.path("a")).unwrap().count();
            assert_eq!(left, usize::from(at == Step::Confirm), "{at:?}");
        }
        // The next try looks where the path leads to now.
        there.remote.files().at_each_step(|_| Ok(()));
        let target = SaveTarget::New(link.join("new"));
        saved(&there.save_as(&mut document, target, true));
        assert_eq!(there.read("b/new"), b"new text");
        assert_eq!(document.path(), Some(&*link.join("new")));
        assert!(!document.is_dirty());
        // A link that moves with the swap leaves the text where it was.
        point_to(&link, "b");
        write(&mut document, "more ");
        let moved = link.clone();
        there.remote.files().at_each_step(move |step| {
            if step == Step::Confirm {
                point_to(&moved, "a");
            }
            Ok(())
        });
        let report = there.save(&mut document);
        let uncertain = SaveOutcome::CommittedDurabilityUncertain;
        assert_eq!(report.outcome, uncertain);
        assert!(document.is_dirty());
        assert_eq!(there.read("b/new"), b"more new text");
    }

    /// Somebody gives the file another name while the new text is on its way.
    /// That name would keep the old text.
    #[test]
    fn another_name_that_is_made_during_the_save_refuses_it() {
        // The second server allows no commands.
        for options in ["Subsystem sftp internal-sftp\n", FILE_TRANSFER_ONLY] {
            let Some(there) = There::with(options) else {
                return;
            };
            for at in [Step::Write, Step::SameAgain] {
                let path = there.remote.write("file", b"text");
                let mut document = there.open("file");
                write(&mut document, "new ");
                let other = there.remote.path("other");
                there.remote.files().at_each_step(move |step| {
                    if step == at {
                        fs::hard_link(&path, &other).unwrap();
                    }
                    Ok(())
                });
                assert_eq!(
                    there.refused(&mut document),
                    "Save As required: multiple hard links"
                );
                assert_eq!(there.read("file"), b"text");
                assert_eq!(there.read("other"), b"text");
                assert_eq!(there.remote.names(), ["file", "other"]);
                fs::remove_file(there.remote.path("other")).unwrap();
            }
        }
    }

    /// A long text takes a while to compare, and the look for other names comes after
    /// that.
    #[test]
    fn a_name_that_is_made_while_the_text_is_compared_refuses_the_save() {
        let Some(there) = There::new() else {
            return;
        };
        // Written just now, so that its time does not tell whether it has changed.
        let path = there.remote.write("file", b"text");
        let mut document = there.open("file");
        write(&mut document, "new ");
        let other = there.remote.path("other");
        there.remote.files().at_each_step(move |step| {
            if step == Step::Compare {
                fs::hard_link(&path, &other).unwrap();
                thread::sleep(QUICK);
            }
            Ok(())
        });
        assert_eq!(
            there.refused(&mut document),
            "Save As required: multiple hard links"
        );
        assert_eq!(there.read("file"), b"text");
        assert_eq!(there.remote.names(), ["file", "other"]);
    }

    /// Somebody changes the file while the server is asked about its other names, in the
    /// second of its last change and with the same length. Only the text tells that, and
    /// for a part that was compared already, the start of the comparison counts.
    #[test]
    fn a_change_in_the_same_second_refuses_the_save() {
        let Some(there) = Remote::with_programs().map(There::on) else {
            return;
        };
        let path = there.remote.path("file");
        // While this is there, `ls` changes the file once.
        let armed = there.work.path().join("armed");
        let time = there.work.path().join("time");
        let script = format!(
            "if [ -e '{armed}' ]; then\n rm '{armed}'\n printf tent >'{path}'\n \
             touch -r '{time}' '{path}'\nfi\nexec /bin/ls \"$@\"",
            armed = armed.display(),
            path = path.display(),
            time = time.display(),
        );
        there.remote.program("ls", &script);
        for takes in [Duration::ZERO, Duration::from_millis(3_500)] {
            there.remote.write("file", b"text");
            let written = fs::metadata(&path).unwrap().modified().unwrap();
            File::create(&time).unwrap().set_modified(written).unwrap();
            let mut document = there.open("file");
            write(&mut document, "new ");
            let is_first = AtomicBool::new(true);
            let arm = armed.clone();
            there.remote.files().at_each_step(move |step| {
                if step == Step::Compare && is_first.swap(false, Ordering::Relaxed) {
                    fs::write(&arm, "").unwrap();
                    thread::sleep(takes);
                }
                Ok(())
            });
            let refusal = there.refused(&mut document);
            assert!(!armed.exists(), "{takes:?}: the server was not asked");
            assert_eq!(refusal, "Destination changed; save conflict", "{takes:?}");
            assert_eq!(there.read("file"), b"tent", "{takes:?}");
        }
    }

    /// A long text is compared once more until each change would show, also when the
    /// time of the file is of no use for that.
    #[test]
    fn a_long_text_is_not_compared_for_ever() {
        let Some(there) = There::new() else {
            return;
        };
        let path = there.remote.write("file", b"text");
        let ahead = std::time::SystemTime::now() + Duration::from_secs(3_600);
        let file = File::options().write(true).open(&path).unwrap();
        file.set_modified(ahead).unwrap();
        let mut document = there.open("file");
        write(&mut document, "new ");
        let looks = Arc::new(AtomicUsize::new(0));
        let seen = looks.clone();
        there.remote.files().at_each_step(move |step| {
            if step == Step::Compare {
                thread::sleep(QUICK);
                if seen.fetch_add(1, Ordering::Relaxed) == 20 {
                    return Err(files::Error::Refused("for ever".into()));
                }
            }
            Ok(())
        });
        saved(&there.save(&mut document));
        assert!(looks.load(Ordering::Relaxed) > 1);
        assert_eq!(there.read("file"), b"new text");
    }

    #[test]
    fn a_change_shows_in_the_time_after_some_seconds() {
        let is_known = |changed, clock, compared| {
            let old = OldText {
                changed,
                began: Instant::now(),
                clock: (clock, Duration::from_millis(1_500)),
                compared: Duration::from_millis(compared),
            };
            old.is_known()
        };
        // The save began 2 seconds before the server's time 1000, or a bit later.
        for (changed, compared, expected) in [
            (995, 0, true),
            (996, 0, false),
            (996, 999, false),
            (996, 1_000, true),
            (1_000, 0, false),
            (1_000, 2_999, false),
            (1_000, 3_000, true),
            // Still to come.
            (9_000, 2_999, false),
            (9_000, 3_000, true),
        ] {
            let found = is_known(changed, 1_000, compared);
            assert_eq!(found, expected, "{changed} {compared}");
        }
        // A server that gives no times.
        assert!(!is_known(0, 0, 0));
        assert!(is_known(0, 0, 3_000));
    }

    /// The last steps hold up the saves of every Instance, so they have an end.
    #[test]
    fn the_last_steps_of_a_save_have_an_end() {
        let Some(there) = There::new() else {
            return;
        };
        there.remote.write("file", b"text");
        let mut document = there.open("file");
        write(&mut document, "new ");
        there.remote.files().at_each_step(|step| {
            if step == Step::Compare {
                thread::sleep(Duration::from_millis(200));
            }
            Ok(())
        });
        LIMIT.set(Some(Duration::from_millis(100)));
        let refused = there.refused(&mut document);
        LIMIT.set(None);
        assert_eq!(refused, "web1 takes too long to answer");
        assert_eq!(there.read("file"), b"text");
        assert_eq!(there.remote.names(), ["file"]);
    }

    /// What others did to the file is said before what the file would lose.
    #[test]
    fn a_change_is_said_before_a_loss() {
        let Some(there) = There::new() else {
            return;
        };
        let other = there.remote.path("other");
        for is_gone in [true, false] {
            let path = there.remote.write("file", b"text");
            // The time tells that it has changed.
            let file = File::options().write(true).open(&path).unwrap();
            let time = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000);
            file.set_modified(time).unwrap();
            let mut document = there.open("file");
            write(&mut document, "new ");
            let other = other.clone();
            there.remote.files().at_each_step(move |step| {
                if step == Step::Permissions {
                    if is_gone {
                        fs::remove_file(&path).unwrap();
                    } else {
                        fs::write(&path, "theirs").unwrap();
                        fs::hard_link(&path, &other).unwrap();
                    }
                }
                Ok(())
            });
            let report = there.save(&mut document);
            assert_eq!(report.outcome, SaveOutcome::NotCommitted);
            assert!(
                matches!(report.error, Some(Error::SaveConflict)),
                "{is_gone}"
            );
        }
        assert_eq!(there.read("file"), b"theirs");
        assert_eq!(there.remote.names(), ["file", "other"]);
    }

    /// A login that allows two things at a time: the file transfer and one command. A
    /// search starts while the text is on its way. The save waits for it, and other
    /// saves do not wait for the save.
    #[test]
    fn a_save_that_waits_for_a_search_holds_up_no_other() {
        let Some(there) = There::with("Subsystem sftp internal-sftp\nMaxSessions 2\n") else {
            return;
        };
        there.remote.write("file", b"text");
        let mut document = there.open("file");
        write(&mut document, "new ");
        let files = there.remote.files();
        let commands = files.commands();
        let started = there.remote.path("started");
        let search = format!("echo >{}; sleep 1000", started.display());
        let is_over = Arc::new(AtomicBool::new(false));
        let (looks, looked) = mpsc::channel();
        let (begun, ends) = (AtomicBool::new(false), is_over.clone());
        files.at_each_step(move |step| {
            if step == Step::Write && !begun.swap(true, Ordering::Relaxed) {
                let (commands, search, ends) = (commands.clone(), search.clone(), ends.clone());
                thread::spawn(move || commands.run(search, &|| ends.load(Ordering::Relaxed)));
                let end = deadline();
                while !started.exists() {
                    assert!(Instant::now() < end, "no search");
                    thread::sleep(Duration::from_millis(1));
                }
                fs::remove_file(&started).unwrap();
            }
            let _ = looks.send(step);
            Ok(())
        });
        let lock = crate::recovery::open_server_save_lock(there.profile.path()).unwrap();
        let waits = thread::spawn(move || {
            while looked.recv_timeout(crate::test_support::timeout()).unwrap() != Step::SameAgain {}
            // It can have the lock for a moment to look whether it can go on.
            let end = Instant::now() + Duration::from_secs(5);
            let mut free = 0;
            while free < 50 {
                assert!(Instant::now() < end, "the lock is held");
                let is_free = crate::recovery::try_lock_file(&lock).unwrap().is_some();
                free = if is_free { free + 1 } else { 0 };
                thread::sleep(Duration::from_millis(1));
            }
            let steps: Vec<_> = looked.try_iter().collect();
            is_over.store(true, Ordering::Relaxed);
            steps
        });
        let report = there.save(&mut document);
        let before = waits.join().unwrap();
        assert!(!before.contains(&Step::Swap), "{before:?}");
        saved(&report);
        assert_eq!(there.read("file"), b"new text");
        assert_eq!(there.remote.names(), ["file"]);
    }

    /// The first command tells how long a server takes at least. Later it can have more to
    /// do, and the text is there already.
    #[test]
    fn a_save_waits_for_a_server_that_got_slow() {
        let Some(there) = Remote::with_programs().map(There::on) else {
            return;
        };
        let slow = there.work.path().join("slow");
        let shell = format!(
            "[ -e '{}' ] && sleep 11\nexec /bin/sh \"$@\"",
            slow.display()
        );
        there.remote.program("sh", &shell);
        there.remote.write("file", b"text");
        let mut document = there.open("file");
        write(&mut document, "new ");
        there.remote.files().at_each_step(move |step| {
            if step == Step::SameAgain {
                fs::write(&slow, "").unwrap();
            }
            Ok(())
        });
        saved(&there.save(&mut document));
        assert_eq!(there.read("file"), b"new text");
    }

    /// The profile has the text of a save before the file has it. After a crash in
    /// between, the older text there would meet a file that others seem to have changed.
    #[test]
    fn a_save_waits_for_its_backup() {
        let Some(mut there) = There::new() else {
            return;
        };
        for (is_new, is_cut) in [(false, false), (true, false), (false, true), (true, true)] {
            there.remote.write("file", b"text");
            let mut document = there.open("file");
            write(&mut document, "new ");
            let new = there.remote.path("new");
            let target = match is_new {
                true => SaveTarget::New(new.clone()),
                false => SaveTarget::Current,
            };
            let (seen, steps) = mpsc::channel();
            let files = there.remote.files();
            files.at_each_step(move |step| {
                let _ = seen.send(step);
                Ok(())
            });
            let snapshot = document.snapshot().unwrap();
            let task = document.prepare_save(&snapshot, target).unwrap();
            let task = document.note_save_as(task);
            let (backup, until) = mpsc::channel();
            let task = task
                .on_server(Some(files.clone()), Earlier::Nothing)
                .after(Some(until));
            let profile = there.profile.path().to_owned();
            let save = thread::spawn(move || task.run(&Cancellation::default(), Some(&profile)));
            let next = |limit| steps.recv_timeout(limit);
            while next(crate::test_support::timeout()).unwrap() != Step::Sync {}
            let early = next(Duration::from_millis(300));
            assert!(early.is_err(), "{is_new}: {early:?} before the backup");
            assert_eq!(there.read("file"), b"text");
            if is_cut {
                files.cut();
            } else {
                drop(backup);
            }
            let report = document.finish_save(save.join().unwrap());
            if is_cut {
                assert_eq!(report.outcome, SaveOutcome::NotCommitted);
                assert!(matches!(report.error, Some(Error::Disconnected)));
                there.remote.connect_again();
                assert_eq!(there.remote.names(), ["file"]);
                continue;
            }
            saved(&report);
            let name = if is_new { "new" } else { "file" };
            assert_eq!(there.read(name), b"new text");
            let _ = fs::remove_file(new);
        }
    }

    /// Somebody takes the name of a Save As while the text is on its way. Some servers
    /// would replace that file.
    #[test]
    fn a_name_that_is_taken_during_a_save_as_stays() {
        let Some(there) = There::new() else {
            return;
        };
        there.remote.write("file", b"text");
        let mut document = there.open("file");
        write(&mut document, "new ");
        let new = there.remote.path("new");
        let theirs = new.clone();
        there.remote.files().at_each_step(move |step| match step {
            Step::SameAgain => {
                fs::write(&theirs, "theirs").unwrap();
                Ok(())
            }
            Step::Swap => Err(files::Error::Refused("a swap".into())),
            _ => Ok(()),
        });
        let report = there.save_to(&mut document, SaveTarget::New(new));
        assert_eq!(report.outcome, SaveOutcome::NotCommitted);
        assert!(matches!(report.error, Some(Error::SaveConflict)));
        assert_eq!(there.read("new"), b"theirs");
        assert_eq!(there.remote.names(), ["file", "new"]);
    }

    /// Another program writes the file after the text was compared.
    #[test]
    fn a_change_during_the_save_is_a_conflict() {
        let Some(there) = There::new() else {
            return;
        };
        let path = there.remote.write("file", b"text");
        let mut document = there.open("file");
        write(&mut document, "new ");
        there.remote.files().at_each_step(move |step| {
            if step == Step::Write {
                fs::write(&path, "other text").unwrap();
            }
            Ok(())
        });
        let report = there.save(&mut document);
        assert!(matches!(report.error, Some(Error::SaveConflict)));
        assert_eq!(there.read("file"), b"other text");
        assert_eq!(there.remote.names(), ["file"]);
    }

    /// Two Instances stand before the last look at the same time. The second
    /// sees what the first did.
    #[test]
    fn two_instances_do_not_save_over_each_other() {
        let Some(there) = There::new() else {
            return;
        };
        there.remote.write("file", b"text");
        let mut one = there.open("file");
        let mut two = there.open("file");
        write(&mut one, "one ");
        write(&mut two, "two ");
        let files = there.remote.files();
        // Whoever comes to the swap waits for the other one, which must not come
        // there as long as the first one stands there.
        let arrived = AtomicUsize::new(0);
        files.at_each_step(move |step| {
            if step == Step::Swap {
                let count = arrived.fetch_add(1, Ordering::AcqRel);
                let until = Instant::now() + Duration::from_millis(500);
                while count == 0 && arrived.load(Ordering::Acquire) < 2 && Instant::now() < until {
                    thread::sleep(Duration::from_millis(5));
                }
            }
            Ok(())
        });
        let save = |document: &mut Document| {
            let snapshot = document.snapshot().unwrap();
            let task = document
                .prepare_save(&snapshot, SaveTarget::Current)
                .unwrap()
                .on_server(Some(files.clone()), Earlier::Nothing);
            let profile = there.profile.path().to_owned();
            thread::spawn(move || task.run(&Cancellation::default(), Some(&profile)))
        };
        let (first, second) = (save(&mut one), save(&mut two));
        let mut saved = 0;
        for (document, save) in [(&mut one, first), (&mut two, second)] {
            let report = document.finish_save(save.join().unwrap());
            match report.outcome {
                SaveOutcome::Saved => saved += 1,
                _ => assert!(matches!(report.error, Some(Error::SaveConflict))),
            }
        }
        assert_eq!(saved, 1);
        assert_eq!(there.remote.names(), ["file"]);
    }

    /// The storage service with a server's file and a local one in it.
    struct Service {
        service: StorageService,
        request: u64,
        done: Vec<Completion>,
    }

    impl Service {
        fn new(there: &There) -> Self {
            let options = OpenOptions {
                working_directory: Some(there.work.path().to_owned()),
                ..OpenOptions::default()
            };
            let profile = Arc::from(there.profile.path());
            let service =
                StorageService::with_stop_flag(options, Arc::default(), Some(profile)).unwrap();
            Self {
                service,
                request: 0,
                done: Vec::new(),
            }
        }

        fn answer(&mut self, job: &Job) -> Result<Response, Error> {
            let deadline = deadline();
            loop {
                if let Some(at) = self.done.iter().position(|done| done.job == job.id) {
                    return self.done.remove(at).result;
                }
                self.done.extend(self.service.try_recv().unwrap());
                assert!(Instant::now() < deadline, "no answer");
                thread::sleep(Duration::from_millis(1));
            }
        }

        fn submit(&mut self, request: Request) -> Job {
            self.request += 1;
            self.service.submit(self.request, request).unwrap()
        }

        fn ask(&mut self, request: Request) -> Result<Response, Error> {
            let job = self.submit(request);
            self.answer(&job)
        }

        fn open(&mut self, request: Request) -> DocumentId {
            match self.ask(request) {
                Ok(Response::Ready { document, .. }) => document,
                other => panic!("{:?}", other.err()),
            }
        }

        fn write(&mut self, document: DocumentId, text: &str) -> Snapshot {
            let expected = self.snapshot(document).revision();
            let range = TextRange::new(0, 0).unwrap();
            let text = text.into();
            self.ask(Request::Replace {
                document,
                expected,
                range,
                text,
            })
            .unwrap();
            self.snapshot(document)
        }

        fn snapshot(&mut self, document: DocumentId) -> Snapshot {
            match self.ask(Request::Snapshot(document)) {
                Ok(Response::Snapshot(snapshot)) => snapshot,
                other => panic!("{:?}", other.err()),
            }
        }

        fn save_there(&mut self, snapshot: Snapshot, files: Files) -> Job {
            self.request += 1;
            self.service
                .submit_save(
                    self.request,
                    snapshot,
                    SaveTarget::Current,
                    Some(files),
                    Earlier::Nothing,
                    None,
                )
                .unwrap()
        }

        fn saved(&mut self, job: &Job) {
            match self.answer(job) {
                Ok(Response::Saved(report)) => saved(&report),
                other => panic!("{:?}", other.err()),
            }
        }
    }

    /// A save on a server that waits holds up no save here, and no save on
    /// another server; only the next one over the same connection.
    #[test]
    fn a_server_that_waits_holds_up_nothing_else() {
        let (Some(there), Some(other)) = (There::new(), There::new()) else {
            return;
        };
        there.remote.write("file", b"text");
        there.remote.write("next", b"text");
        other.remote.write("file", b"text");
        let here = there.work.path().join("local");
        fs::write(&here, "text").unwrap();
        let mut service = Service::new(&there);
        let mut fetched = |there: &There, name: &str| {
            let fetched = there.fetch(&there.remote.path(name)).unwrap();
            let document = service.open(Request::OpenFetched(Box::new(fetched)));
            service.write(document, "new ")
        };
        let file = fetched(&there, "file");
        let next = fetched(&there, "next");
        // The two have a lock file each, as they would on two computers.
        let far = fetched(&other, "file");
        let local = service.open(Request::Open(here.clone()));
        let local = service.write(local, "new ");

        let (arrive, arrived) = mpsc::channel();
        let (go, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        there.remote.files().at_each_step(move |step| {
            if step == Step::Swap {
                arrive.send(()).unwrap();
                let gate = gate.lock().unwrap();
                gate.recv_timeout(Duration::from_secs(20)).unwrap();
            }
            Ok(())
        });
        let save = service.save_there(file, there.remote.files());
        arrived.recv_timeout(Duration::from_secs(20)).unwrap();

        let target = SaveTarget::Current;
        let snapshot = local;
        let job = service.submit(Request::Save { snapshot, target });
        service.saved(&job);
        assert_eq!(fs::read(&here).unwrap(), b"new text");
        let busy = service.snapshot(next.document());
        let job = service.save_there(busy, there.remote.files());
        assert!(matches!(service.answer(&job), Err(Error::Busy)));
        let far = service.save_there(far, other.remote.files());

        go.send(()).unwrap();
        service.saved(&save);
        service.saved(&far);
        assert_eq!(there.read("file"), b"new text");
        go.send(()).unwrap();
        let job = service.save_there(next, there.remote.files());
        service.saved(&job);
        assert_eq!(there.read("next"), b"new text");
    }

    /// The end of ede during a save gives the old or the new file, and waits
    /// for no longer than the connection stays.
    #[test]
    fn a_save_ends_with_the_service() {
        let Some(there) = There::new() else {
            return;
        };
        there.remote.write("file", b"text");
        let mut service = Service::new(&there);
        let fetched = there.fetch(&there.remote.path("file")).unwrap();
        let document = service.open(Request::OpenFetched(Box::new(fetched)));
        let snapshot = service.write(document, "new ");
        let (arrive, arrived) = mpsc::channel();
        there.remote.files().at_each_step(move |step| {
            if step == Step::Write {
                arrive.send(()).unwrap();
                thread::sleep(Duration::from_millis(100));
            }
            Ok(())
        });
        let _save = service.save_there(snapshot, there.remote.files());
        arrived.recv_timeout(Duration::from_secs(20)).unwrap();
        service.service.shutdown().wait().unwrap();
        assert_eq!(there.read("file"), b"text");
        assert_eq!(there.remote.names(), ["file"]);
        assert!(there.is_work_empty());
    }

    /// Whoever cancels the open of a file that is here already leaves nothing.
    #[test]
    fn a_fetched_file_that_nobody_wants_goes() {
        let Some(there) = There::new() else {
            return;
        };
        there.remote.write("file", b"text");
        let mut service = Service::new(&there);
        let fetched = there.fetch(&there.remote.path("file")).unwrap();
        let job = service.submit(Request::OpenFetched(Box::new(fetched)));
        service.service.close(job.document);
        assert!(service.answer(&job).is_err());
        service.service.shutdown().wait().unwrap();
        assert!(there.is_work_empty());
    }

    #[test]
    fn a_save_to_a_new_name_takes_no_other_file() {
        let Some(there) = There::new() else {
            return;
        };
        let options = || OpenOptions {
            working_directory: Some(there.work.path().to_owned()),
            ..OpenOptions::default()
        };
        // A Tab without a file, and one with a file of the server.
        let mut document = Document::new(options()).unwrap();
        write(&mut document, "text");
        let path = there.remote.path("new");
        saved(&there.save_to(&mut document, SaveTarget::New(path.clone())));
        assert_eq!(there.read("new"), b"text");
        assert_eq!(mode(&path), 0o600);
        assert_eq!(document.path(), Some(&*path));
        write(&mut document, "more ");
        saved(&there.save(&mut document));
        assert_eq!(there.read("new"), b"more text");

        write(&mut document, "and ");
        let other = there.remote.write("other", b"other");
        let report = there.save_to(&mut document, SaveTarget::New(other.clone()));
        assert!(matches!(report.error, Some(Error::SaveConflict)));
        let capitals = there.remote.path("OTHER");
        if capitals.exists() {
            let report = there.save_to(&mut document, SaveTarget::New(capitals));
            assert!(matches!(report.error, Some(Error::SaveConflict)));
            assert_eq!(there.read("other"), b"other");
        } else {
            eprintln!("skipped: capital letters matter in this folder");
        }
        // It appears just before the swap, and just before the rename.
        for at in [Step::Sync, Step::Swap] {
            fs::remove_file(&other).unwrap();
            let made = other.clone();
            there.remote.files().at_each_step(move |step| {
                if step == at {
                    fs::write(&made, "other").unwrap();
                }
                Ok(())
            });
            let report = there.save_to(&mut document, SaveTarget::New(other.clone()));
            assert_eq!(report.outcome, SaveOutcome::NotCommitted, "{at:?}");
            assert!(matches!(report.error, Some(Error::SaveConflict)), "{at:?}");
            assert_eq!(there.read("other"), b"other");
            assert_eq!(there.remote.names(), ["new", "other"], "{at:?}");
        }
        assert_eq!(document.path(), Some(&*path));
        let missing = there.remote.path("no/folder");
        let report = there.save_to(&mut document, SaveTarget::New(missing));
        assert_eq!(report.outcome, SaveOutcome::NotCommitted);
    }

    #[test]
    fn a_server_without_a_swap_in_one_step_keeps_its_file() {
        let options = "Subsystem sftp internal-sftp -P posix-rename\n";
        let Some(there) = There::with(options) else {
            return;
        };
        there.remote.write("file", b"text");
        let mut document = there.open("file");
        write(&mut document, "new ");
        assert_eq!(
            there.refused(&mut document),
            "Save As required: web1 cannot replace a file in one step"
        );
        assert_eq!(there.read("file"), b"text");
        let other = there.remote.path("other");
        saved(&there.save_to(&mut document, SaveTarget::New(other)));
        assert_eq!(there.read("other"), b"new text");
    }

    #[test]
    #[ignore = "run in release mode; prints how long files take"]
    fn how_long_files_take() {
        let Some(there) = There::new() else {
            return;
        };
        for mib in [1, 64] {
            let line = b"The quick brown fox jumps over the lazy dog, 0123456789 again.\n\n";
            let text = line.repeat(mib << 14);
            there.remote.write("file", &text);
            let (mut opens, mut saves) = (Vec::new(), Vec::new());
            for _ in 0..5 {
                let start = Instant::now();
                let mut document = there.open("file");
                opens.push(start.elapsed().as_millis());
                write(&mut document, "x");
                let start = Instant::now();
                saved(&there.save(&mut document));
                saves.push(start.elapsed().as_millis());
            }
            assert!(there.read("file") == [b"xxxxx".as_slice(), &text].concat());
            opens.sort_unstable();
            saves.sort_unstable();
            println!("{mib} MiB: open {opens:?} ms, save {saves:?} ms");
        }
    }

    /// Names are bytes, and ede changes nothing about them.
    #[test]
    fn a_file_keeps_its_name() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let Some(there) = There::new() else {
            return;
        };
        let mut names: Vec<&[u8]> = vec![b"-rf", b" a  b ", b"it's", b"a\nb", b"%20?#"];
        if cfg!(target_os = "linux") {
            names.push(b"\xff\xfe");
        }
        for name in names {
            let path = there.remote.write(OsStr::from_bytes(name), b"text");
            let mut document = there.open_path(&path).unwrap();
            write(&mut document, "new ");
            saved(&there.save(&mut document));
            assert_eq!(fs::read(&path).unwrap(), b"new text");
            assert_eq!(there.remote.names().len(), 1);
            fs::remove_file(path).unwrap();
        }
    }

    /// A document follows a rename in its path, also when that goes through
    /// links and only the server knows where the file is now. Another file in
    /// its place, which looks the same but for its text, is never replaced.
    #[test]
    fn a_file_is_saved_after_a_rename_in_its_path() {
        let Some(there) = There::new() else {
            return;
        };
        let old = there.remote.path("real/old");
        let new = there.remote.path("real/new");
        fs::create_dir_all(&old).unwrap();
        std::os::unix::fs::symlink("real", there.remote.path("link")).unwrap();
        fs::write(old.join("file"), "text").unwrap();
        for through in ["real", "link"] {
            let path = |name: &str| there.remote.path(through).join(name);
            let mut document = there.open_path(&path("old/file")).unwrap();
            write(&mut document, "new ");
            fs::rename(&old, &new).unwrap();
            document.retarget(&path("old"), &path("new"));
            let known = document.file_observation().unwrap();
            let seen = there.observe(&path("new/file"));
            assert!(known.has_moved_to(&seen));
            saved(&there.save(&mut document));
            assert_eq!(document.path(), Some(path("new/file").as_path()));
            assert_eq!(
                document.file_observation(),
                Some(there.observe(&path("new/file")))
            );
            assert_eq!(fs::read(new.join("file")).unwrap(), b"new text");
            assert!(!old.exists());
            fs::rename(&new, &old).unwrap();
            fs::write(old.join("file"), "text").unwrap();
        }
        let path = |name: &str| there.remote.path("link").join(name);
        let mut document = there.open_path(&path("old/file")).unwrap();
        write(&mut document, "new ");
        let time = fs::metadata(old.join("file")).unwrap().modified().unwrap();
        fs::rename(&old, &new).unwrap();
        fs::write(new.join("file"), "TEXT").unwrap();
        let file = File::options().write(true).open(new.join("file")).unwrap();
        file.set_modified(time).unwrap();
        document.retarget(&path("old"), &path("new"));
        let known = document.file_observation().unwrap();
        assert!(known.has_moved_to(&there.observe(&path("new/file"))));
        assert!(there.refused(&mut document).contains("changed"));
        assert_eq!(fs::read(new.join("file")).unwrap(), b"TEXT");
        // Once the server has said where it is, the place counts again.
        document.locate(there.remote.path("elsewhere"));
        assert_ne!(document.file_observation(), Some(known));
        assert!(there.refused(&mut document).contains("changed"));
    }

    /// A changed file gives its new text to a document without edits.
    #[test]
    fn a_changed_file_is_read_again() {
        let Some(there) = There::new() else {
            return;
        };
        let path = there.remote.write("file", b"text");
        let mut document = there.open("file");
        let files = there.remote.files();
        let cancel = Cancellation::default();
        let seen = crate::document::observe_on(&files, &path, &cancel).unwrap();
        assert_eq!(document.file_observation(), Some(seen));
        fs::write(&path, "another text").unwrap();
        let seen = crate::document::observe_on(&files, &path, &cancel).unwrap();
        assert_ne!(document.file_observation(), Some(seen.clone()));
        let task = document.prepare_refresh().unwrap();
        assert!(matches!(task.run(&cancel), Err(Error::Disconnected)));
        let task = document.prepare_refresh().unwrap();
        let prepared = task
            .on_server(Some(files))
            .expect_observation(seen)
            .run(&cancel)
            .unwrap();
        assert!(document.finish_refresh(prepared, &cancel).unwrap().changed);
        write(&mut document, "yet ");
        saved(&there.save(&mut document));
        assert_eq!(there.read("file"), b"yet another text");
    }

    #[test]
    fn a_big_file_can_be_cancelled() {
        let Some(there) = There::new() else {
            return;
        };
        let path = there.remote.write("file", &vec![b'x'; 40_000_000]);
        let cancel = Cancellation::default();
        let files = there.remote.files();
        let started = Instant::now();
        let result = fetch(
            &files,
            &path,
            there.work.path(),
            0,
            &cancel,
            |done, size| {
                assert_eq!(size, 40_000_000);
                if done > 1_000_000 {
                    cancel.cancel();
                }
            },
        );
        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(there.is_work_empty());
        assert!(Instant::now() < deadline() && started.elapsed() < Duration::from_secs(20));
        // It takes no more than half of what is free.
        for (free, has_room) in [(79_000_000, false), (81_000_000, true)] {
            let fetch = || {
                fetch(
                    &files,
                    &path,
                    there.work.path(),
                    512 << 20,
                    &Cancellation::default(),
                    |_, _| {},
                )
            };
            let result = platform::free_space_override::with(move |_| Some(free), fetch);
            match result {
                Ok(_) => assert!(has_room),
                Err(Error::ResourceLimit(_)) => assert!(!has_room),
                Err(other) => panic!("{other}"),
            }
        }
    }

    /// Only the beginning of a file that is no text is read.
    #[test]
    fn a_big_file_that_is_no_text_is_refused_soon() {
        let Some(there) = There::new() else {
            return;
        };
        let path = there.remote.write("file", &vec![0; 40_000_000]);
        let mut most = 0;
        let files = there.remote.files();
        let cancel = Cancellation::default();
        let folder = there.work.path();
        let result = fetch(&files, &path, folder, 0, &cancel, |done, _| most = done);
        assert!(matches!(result, Err(Error::Binary)));
        assert!(most < 40_000_000);
        assert!(there.is_work_empty());
    }

    /// Nothing is told about the text before all of it is here.
    #[test]
    fn progress_ends_with_the_whole_file() {
        let Some(there) = There::new() else {
            return;
        };
        let path = there.remote.write("file", &vec![b'x'; 3_000_000]);
        let mut last = (0, 0);
        let files = there.remote.files();
        let cancel = Cancellation::default();
        fetch(
            &files,
            &path,
            there.work.path(),
            0,
            &cancel,
            |done, size| {
                assert!(done >= last.0);
                last = (done, size);
            },
        )
        .unwrap();
        assert_eq!(last, (3_000_000, 3_000_000));
    }
}
