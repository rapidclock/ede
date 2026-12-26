//! Files on a server: read as a whole into the working folder, and saved with
//! the care of a local save (see [`super::save`]).
//!
//! The connection is not kept here. Who asks for work passes the [`Files`] of
//! the connection that there is at that moment.

use super::{
    Cancellation, Error,
    history::State,
    index::Validator,
    model::{Baseline, Place},
    platform::{self, Version},
    save::SaveTarget,
    source::Reader,
};
use crate::ssh::{
    files::{self, Attributes, Files, New, Step},
    loss::Loss,
};
use std::{
    io,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

/// The free space that stays on a server besides the new file.
const HEADROOM: u64 = 1024 * 1024;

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
    // Once more when the file changed meanwhile.
    for _ in 0..2 {
        platform::reserve(file.as_file(), version.len, headroom)?;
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
    cancel: &Cancellation,
) -> Result<(PathBuf, Version), Error> {
    let stop = &|| cancel.is_cancelled();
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

/// A save to a server.
pub(super) struct ServerSave<'a> {
    pub files: &'a Files,
    pub reader: &'a Reader,
    /// What to save.
    pub state: State,
    pub cancel: &'a Cancellation,
    /// The folder of the profile, which has the lock for the last steps.
    pub profile: Option<&'a Path>,
}

impl ServerSave<'_> {
    /// Save. `committed` is set once the file with the user's name can be the
    /// new one.
    pub(super) fn run(
        &self,
        target: &SaveTarget,
        baseline: Option<&Baseline>,
        committed: &mut bool,
    ) -> Result<Baseline, Error> {
        match (target, baseline) {
            (SaveTarget::New(path), _) => self.create(path, committed),
            (SaveTarget::Current, Some(baseline)) if baseline.place == Place::Server => {
                self.replace(baseline, committed)
            }
            (SaveTarget::Current, _) => Err(Error::SaveAsRequired("unnamed document")),
        }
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

    /// Put a new file in the place of the one that was opened.
    fn replace(&self, baseline: &Baseline, committed: &mut bool) -> Result<Baseline, Error> {
        let stop = &|| self.is_stopped();
        let files = self.files;
        let server = files.server();
        files.step(Step::Same)?;
        self.check_same(baseline)?;
        self.check_text(baseline)?;

        files.step(Step::Faithful)?;
        if baseline.version.mode & 0o7000 != 0 {
            return Err(Error::SaveAsRequired("special permissions or flags"));
        }
        match files.loss(&baseline.resolved, stop)? {
            Loss::None => {}
            Loss::Links => return Err(Error::SaveAsRequired("multiple hard links")),
            Loss::AccessList => {
                return Err(Error::SaveAsRequired(
                    "extended attributes, ACLs or filesystem flags",
                ));
            }
            Loss::Unknown => {
                return Err(Error::Server(format!(
                    "Save As required: unable to check hard links and ACLs on {server}"
                )));
            }
        }
        if !files.can_replace()? {
            return Err(Error::Server(format!(
                "Save As required: {server} cannot replace a file in one step"
            )));
        }

        let folder = baseline.resolved.parent().ok_or(Error::InvalidRange)?;
        let mut new = self.write(folder)?;
        files.step(Step::Permissions)?;
        let written = preserve(&new, &baseline.version, stop)?;
        files.step(Step::Sync)?;
        new.finish(stop)?;

        let lock = self
            .profile
            .map(crate::recovery::open_server_save_lock)
            .transpose()?;
        let _guard = lock
            .as_ref()
            .map(|lock| crate::recovery::lock_file(lock, self.cancel))
            .transpose()
            .map_err(|error| self.cancel.check().err().unwrap_or(Error::Io(error)))?;
        files.step(Step::SameAgain)?;
        self.check_same(baseline)?;
        self.cancel.check()?;

        files.step(Step::Swap)?;
        named(new.replace(&baseline.resolved, NEVER), committed)?;
        self.confirm(&baseline.supplied, &baseline.resolved, &written)
    }

    /// Save to a path where nothing is.
    fn create(&self, path: &Path, committed: &mut bool) -> Result<Baseline, Error> {
        let stop = &|| self.is_stopped();
        let files = self.files;
        let folder = path.parent().ok_or(Error::InvalidRange)?;
        let name = path.file_name().ok_or(Error::InvalidRange)?;
        let resolved = files.resolve(folder, stop)?.join(name);
        self.check_free(&resolved)?;
        let mut new = self.write(resolved.parent().ok_or(Error::InvalidRange)?)?;
        files.step(Step::Sync)?;
        let written = regular(new.look(stop)?)?;
        new.finish(stop)?;
        self.check_free(&resolved)?;
        self.cancel.check()?;

        files.step(Step::Swap)?;
        let renamed = named(new.rename(&resolved, NEVER), committed);
        if let Err(error) = renamed {
            // Servers do not say that the name is taken.
            let is_refused = !*committed;
            let taken = is_refused.then(|| self.check_free(&resolved).err());
            return Err(taken.flatten().unwrap_or(error));
        }
        self.confirm(path, &resolved, &written)
    }

    /// Nothing may have this name on the server.
    fn check_free(&self, path: &Path) -> Result<(), Error> {
        match self.files.look(path, &|| self.is_stopped()) {
            Ok(_) => Err(Error::SaveConflict),
            Err(files::Error::NoSuchFile) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// The path leads to the same file as it did, and that looks the same.
    fn check_same(&self, baseline: &Baseline) -> Result<(), Error> {
        let (resolved, version) =
            observe(self.files, &baseline.supplied, self.cancel).map_err(changed_when_missing)?;
        // Compared by bytes: `Path` takes some different texts for the same.
        if resolved.as_os_str() != baseline.resolved.as_os_str() || version != baseline.version {
            return Err(Error::SaveConflict);
        }
        Ok(())
    }

    /// The file has the text that it had. Its time does not tell, as it has
    /// whole seconds only.
    fn check_text(&self, baseline: &Baseline) -> Result<(), Error> {
        let text = Text {
            reader: self.reader,
            state: baseline.state,
        };
        let mut kept = None;
        let mut expected = Vec::new();
        let mut take = |place: u64, piece: &[u8]| {
            expected.resize(piece.len(), 0);
            let same = text.read(place, &mut expected).and_then(|()| {
                if expected == piece {
                    Ok(())
                } else {
                    Err(Error::SaveConflict)
                }
            });
            through(same, &mut kept)
        };
        let stop = &|| self.is_stopped();
        let is_whole = self
            .files
            .read(&baseline.resolved, text.len(), &mut take, stop);
        match is_whole {
            Ok(true) => Ok(()),
            Ok(false) => Err(Error::SaveConflict),
            Err(error) => Err(kept.unwrap_or_else(|| changed_when_missing(error.into()))),
        }
    }

    /// Write the text into a new file in `folder`.
    fn write(&self, folder: &Path) -> Result<New<'_>, Error> {
        let stop = &|| self.is_stopped();
        let text = self.text();
        self.files.step(Step::Room)?;
        let space = self.files.space(folder, stop)?;
        if space.is_some_and(|space| space <= text.len().saturating_add(HEADROOM)) {
            return Err(Error::Server(format!(
                "Insufficient disk space on {}",
                self.files.server()
            )));
        }
        self.files.step(Step::Create)?;
        let new = self.files.create(folder.join(files::new_name()?), stop)?;
        self.files.step(Step::Write)?;
        let mut kept = None;
        let mut give = |place: u64, piece: &mut [u8]| through(text.read(place, piece), &mut kept);
        let written = new.write(text.len(), &mut give, stop);
        written.map_err(|error| kept.unwrap_or_else(|| error.into()))?;
        Ok(new)
    }

    /// Look at the file that has the user's name now. Nothing stops this: the
    /// save has happened.
    fn confirm(
        &self,
        supplied: &Path,
        resolved: &Path,
        written: &Version,
    ) -> Result<Baseline, Error> {
        self.files.step(Step::Confirm)?;
        let version = regular(self.files.look(resolved, NEVER)?)?;
        let is_written = version.len == self.text().len()
            && (version.mode, version.uid, version.gid) == (written.mode, written.uid, written.gid);
        if !is_written {
            return Err(Error::SaveConflict);
        }
        Ok(Baseline {
            state: self.state,
            supplied: supplied.to_owned(),
            resolved: resolved.to_owned(),
            version,
            place: Place::Server,
        })
    }
}

const NEVER: files::Stop = &|| false;

/// A file that is not there, or is no file any more, has changed.
fn changed_when_missing(error: Error) -> Error {
    match error {
        Error::Io(error) if error.kind() == io::ErrorKind::NotFound => Error::SaveConflict,
        Error::UnsupportedType => Error::SaveConflict,
        error => error,
    }
}

/// How giving the new file its name went. When the connection ends before the
/// answer, it can have happened.
fn named(result: Result<(), files::Error>, committed: &mut bool) -> Result<(), Error> {
    *committed = matches!(result, Ok(()) | Err(files::Error::Gone));
    Ok(result?)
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
mod tests {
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

    /// A server, and what an Instance has here.
    struct There {
        remote: Remote,
        work: tempfile::TempDir,
        profile: tempfile::TempDir,
    }

    impl There {
        fn new() -> Option<Self> {
            Remote::new().map(Self::on)
        }

        fn with(options: &str) -> Option<Self> {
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

        fn fetch(&self, path: &Path) -> Result<Fetched, Error> {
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

        fn open(&self, name: &str) -> Document {
            self.open_path(&self.remote.path(name)).unwrap()
        }

        fn save_to(&self, document: &mut Document, target: SaveTarget) -> SaveReport {
            let snapshot = document.snapshot().unwrap();
            let task = document.prepare_save(&snapshot, target).unwrap();
            let files = Some(self.remote.files());
            let done = task
                .on_server(files)
                .run(&Cancellation::default(), Some(self.profile.path()));
            document.finish_save(done)
        }

        fn save(&self, document: &mut Document) -> SaveReport {
            self.save_to(document, SaveTarget::Current)
        }

        /// What a save does that has to fail before the swap.
        #[track_caller]
        fn refused(&self, document: &mut Document) -> String {
            let report = self.save(document);
            assert_eq!(report.outcome, SaveOutcome::NotCommitted);
            assert!(document.is_dirty());
            report.error.unwrap().to_string()
        }

        fn is_work_empty(&self) -> bool {
            fs::read_dir(self.work.path()).unwrap().next().is_none()
        }

        fn read(&self, name: &str) -> Vec<u8> {
            fs::read(self.remote.path(name)).unwrap()
        }
    }

    /// Put `text` before everything else.
    fn write(document: &mut Document, text: &str) {
        let range = TextRange::new(0, 0).unwrap();
        let edits = [Edit { range, text }];
        document
            .apply(document.revision(), edits, &Cancellation::default())
            .unwrap();
    }

    #[track_caller]
    fn saved(report: &SaveReport) {
        assert_eq!(report.outcome, SaveOutcome::Saved, "{:?}", report.error);
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().mode() & 0o7777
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

    const SAVING: [Step; 11] = [
        Step::Same,
        Step::Faithful,
        Step::Room,
        Step::Create,
        Step::Write,
        Step::Permissions,
        Step::Sync,
        Step::SameAgain,
        Step::Swap,
        Step::Confirm,
        // There is no such step in a save.
        Step::Look,
    ];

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
                Step::Write | Step::Permissions | Step::Sync | Step::SameAgain | Step::Swap
            );
            assert_eq!(left, usize::from(is_there), "{at:?}");

            // The next login cleans up, before the Tab does anything.
            there.remote.connect_again();
            assert_eq!(there.remote.names(), ["file"], "{at:?}");
            let report = there.save(&mut document);
            if at == Step::Confirm {
                assert!(matches!(report.error, Some(Error::SaveConflict)));
            } else {
                saved(&report);
                assert!(there.read("file") == new.as_bytes(), "{at:?}");
            }
        }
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
                let mut names = fs::read_dir(&folder).unwrap().map(|name| name.unwrap());
                let new = names.find(|name| name.file_name() != "file").unwrap();
                fs::rename(new.path(), folder.join("file")).unwrap();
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
        for at in &SAVING[..9] {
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
                let mut special = there.open("file");
                write(&mut special, "new ");
                assert_eq!(
                    there.refused(&mut special),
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
                saved(&there.save(&mut document));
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
                .on_server(Some(files.clone()));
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
                .submit_save_on_server(self.request, snapshot, SaveTarget::Current, files)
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
        let result = fetch(
            &files,
            &path,
            there.work.path(),
            u64::MAX / 2,
            &Cancellation::default(),
            |_, _| {},
        );
        assert!(matches!(result, Err(Error::ResourceLimit(_))));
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
