//! ede's ssh folder: where the files are that ede generates for `ssh`, and
//! from the first login on the sockets of its connections and the pipes for
//! the messages of `ssh`.
//!
//! Each Instance has one. It is not simply a folder of the profile, for two
//! reasons:
//!
//! - `ssh` puts the path of the generated file into the command line of a jump
//!   host's `ssh` without quotes, so the path must be plain: letters, digits,
//!   `/`, `.`, `_` and `-`.
//! - The path of a socket can have only about 100 bytes, so the path must be
//!   short.
//!
//! The folder is the first of these that is both, and that ede can create:
//!
//! 1. `s` in the Instance's own folder in the profile;
//! 2. `ede-ID` in `$XDG_RUNTIME_DIR`;
//! 3. `ede-UID-ID` in `/tmp`,
//!
//! where `ID` is the start of the Instance's id. Only the user can enter it.
//! The path of a folder outside the profile is written to `ssh-folder` in the
//! Instance's folder, and [`remove`] finds it there when the Instance ends, or
//! at the next start when it was killed.
//!
//! This is the only place in `crate::ssh` that writes.

use crate::working_folder::WorkingFolder;
use nix::{
    sys::stat::Mode,
    unistd::{geteuid, mkfifo},
};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    hash::{BuildHasher, RandomState},
    io::{self, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

/// The longest path of the folder. A socket in it adds 9 bytes, `ssh` adds 17
/// more while it makes one, and macOS allows 104 with the final NUL.
const PATH_BYTES: usize = 71;
/// How many digits of the Instance's id are in a name outside the profile.
const ID_DIGITS: usize = 8;
/// How often one more digit is tried when the name is taken.
const NAMES: usize = 8;
/// The file in the Instance's folder that names a folder outside the profile.
const NOTE: &str = "ssh-folder";
/// The folder inside the profile.
const INSIDE: &str = "s";

const NO_PLACE: &str = "No place for ede's ssh files: the paths are too long or hold blanks. \
                        Set XDG_RUNTIME_DIR to a short folder with a plain name.";

/// Where a folder outside the profile can be.
#[derive(Clone, Debug)]
struct Places {
    /// `$XDG_RUNTIME_DIR`.
    runtime: Option<PathBuf>,
    /// `/tmp`. Not `$TMPDIR`: on a Mac that path is too long.
    shared: PathBuf,
}

impl Default for Places {
    fn default() -> Self {
        Self {
            runtime: std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
            shared: "/tmp".into(),
        }
    }
}

/// ede's ssh folder, created when it is first needed. Clones share it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Folder {
    /// Tells the Instance's own folder, once the profile is open.
    work: WorkingFolder,
    places: Places,
    /// The folder, once it was created.
    path: Arc<Mutex<Option<PathBuf>>>,
    /// Set when ede ends.
    closed: Arc<AtomicBool>,
}

/// A generated file, a socket, a pipe, or a name for a socket that `ssh`
/// makes. What has the name is removed when this is dropped.
#[derive(Debug)]
pub(crate) struct Written(PathBuf);

impl Written {
    /// The path that `ssh` is given.
    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Written {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// The two ends of a pipe that has a name.
#[derive(Debug)]
pub(crate) struct Pipe {
    pub reader: File,
    /// Keeps the pipe from being at its end while nobody writes.
    _writer: File,
}

impl Folder {
    /// The ssh folder of the Instance with this folder for working files.
    pub(crate) fn new(work: WorkingFolder) -> Self {
        Self {
            work,
            ..Self::default()
        }
    }

    /// Use other folders than the user's, for tests.
    #[cfg(test)]
    pub(crate) fn within(work: WorkingFolder, runtime: Option<&Path>, shared: &Path) -> Self {
        Self {
            work,
            places: Places {
                runtime: runtime.map(Path::to_owned),
                shared: shared.to_owned(),
            },
            ..Self::default()
        }
    }

    /// Write a file for `ssh` that only the user can read.
    ///
    /// The folder can disappear while ede runs: `$XDG_RUNTIME_DIR` goes with
    /// the user's last login, and `/tmp` is cleaned by age. ede then makes a
    /// new one.
    pub(crate) fn write(&self, bytes: &[u8]) -> io::Result<Written> {
        self.with_name('c', |path| {
            let mut file = private().create_new(true).open(path)?;
            // Removed when it is not written whole.
            let written = Written(path.to_owned());
            file.write_all(bytes)?;
            Ok(written)
        })
    }

    /// Make a pipe with a name, for the messages of one `ssh`. Both ends are
    /// open here and never wait: a read of the empty pipe says so, also before
    /// `ssh` has opened it and after `ssh` has ended.
    pub(crate) fn pipe(&self) -> io::Result<(Written, Pipe)> {
        self.with_name('l', |path| {
            mkfifo(path, Mode::S_IRUSR | Mode::S_IWUSR)?;
            let name = Written(path.to_owned());
            let never_wait = nix::libc::O_NONBLOCK | nix::libc::O_NOFOLLOW;
            let reader = File::options()
                .read(true)
                .custom_flags(never_wait)
                .open(path)?;
            let writer = private().custom_flags(never_wait).open(path)?;
            let pipe = Pipe {
                reader,
                _writer: writer,
            };
            Ok((name, pipe))
        })
    }

    /// Make a socket on which this Instance listens.
    pub(crate) fn socket(&self) -> io::Result<(Written, UnixListener)> {
        self.with_name('a', |path| {
            let listener = UnixListener::bind(path)?;
            Ok((Written(path.to_owned()), listener))
        })
    }

    /// A name for a socket that `ssh` makes. Nothing has it now.
    pub(crate) fn name(&self) -> io::Result<Written> {
        self.with_name('m', |path| match fs::symlink_metadata(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Ok(Written(path.to_owned()))
            }
            Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
            Err(error) => Err(error),
        })
    }

    /// Call `make` with a new name in the folder, and with another one when
    /// the name is taken.
    fn with_name<T>(&self, kind: char, make: impl Fn(&Path) -> io::Result<T>) -> io::Result<T> {
        let folder = self.ready()?;
        for _ in 0..32 {
            match make(&folder.join(format!("{kind}{:08x}", random()))) {
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::AlreadyExists | io::ErrorKind::AddrInUse
                    ) => {}
                result => return result,
            }
        }
        Err(io::Error::other("Could not create a file for ssh"))
    }

    /// The folder, which exists and which only the user can enter.
    pub(crate) fn ready(&self) -> io::Result<PathBuf> {
        // The working files are in the Instance's folder. This can wait for
        // the profile, so it comes before the lock.
        let instance = self
            .work
            .wait(|| self.closed.load(Ordering::Acquire))?
            .parent()
            .ok_or_else(|| io::Error::other(NO_PLACE))?;
        let mut current = self.path.lock().unwrap_or_else(|lock| lock.into_inner());
        if self.closed.load(Ordering::Acquire) {
            return Err(io::Error::other("ede is closing"));
        }
        if let Some(path) = &*current
            && is_ours(path)
        {
            return Ok(path.clone());
        }
        let path = create(instance, &self.places)?;
        *current = Some(path.clone());
        Ok(path)
    }

    /// Create and write nothing from now on. The profile's registry removes
    /// the folder when it takes the Instance out of the profile.
    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::Release);
        // A folder that is being created now is there when this returns.
        drop(self.path.lock());
    }
}

/// Create a folder for the Instance whose own folder is `instance`.
fn create(instance: &Path, places: &Places) -> io::Result<PathBuf> {
    let inside = instance.join(INSIDE);
    // Only the user can enter the profile, so one that is there is ede's own.
    if fits(&inside) && (is_ours(&inside) || make(&inside).is_ok()) {
        let _ = fs::remove_file(instance.join(NOTE));
        return Ok(inside);
    }
    let id = instance
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|id| id.len() > ID_DIGITS + NAMES)
        .ok_or_else(|| io::Error::other(NO_PLACE))?;
    let user = geteuid();
    let outside = [
        places
            .runtime
            .as_ref()
            .filter(|runtime| runtime.is_absolute())
            .map(|runtime| (runtime, "ede-".to_owned())),
        Some((&places.shared, format!("ede-{user}-"))),
    ];
    let mut last = None;
    for (parent, prefix) in outside.into_iter().flatten() {
        for digits in ID_DIGITS..ID_DIGITS + NAMES {
            let path = parent.join(format!("{prefix}{}", &id[..digits]));
            if !fits(&path) {
                break;
            }
            match make(&path) {
                Ok(()) => {}
                // Only a new folder is safe to use, whoever made this one.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    last = Some(error);
                    continue;
                }
                Err(error) => {
                    last = Some(error);
                    break;
                }
            }
            let note = instance.join(NOTE);
            let noted = private()
                .create(true)
                .truncate(true)
                .open(&note)
                .and_then(|mut file| file.write_all(path.as_os_str().as_bytes()));
            if let Err(error) = noted {
                // Nobody would find the folder after a crash.
                let _ = fs::remove_dir(&path);
                return Err(error);
            }
            return Ok(path);
        }
    }
    Err(match last {
        Some(error) => io::Error::new(
            error.kind(),
            format!("No place for ede's ssh files: {error}"),
        ),
        None => io::Error::other(NO_PLACE),
    })
}

/// Remove the ssh folder of the Instance whose own folder is `instance`, in
/// the profile and outside it.
///
/// Outside the profile only a folder is removed that has the name ede gives
/// one, belongs to the user and is closed to others.
pub(crate) fn remove(instance: &Path) -> io::Result<()> {
    let note = instance.join(NOTE);
    match fs::read(&note) {
        Ok(path) => {
            let path = Path::new(std::ffi::OsStr::from_bytes(&path));
            if is_named_for(path, instance) && is_ours(path) {
                fs::remove_dir_all(path)?;
            }
            absent(fs::remove_file(&note))?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    absent(fs::remove_dir_all(instance.join(INSIDE)))
}

fn absent(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Whether `path` has the form of a folder outside the profile for the
/// Instance whose own folder is `instance`.
fn is_named_for(path: &Path, instance: &Path) -> bool {
    let (Some(name), Some(id)) = (
        path.file_name().and_then(|name| name.to_str()),
        instance.file_name().and_then(|name| name.to_str()),
    ) else {
        return false;
    };
    let digits = name.strip_prefix("ede-").map(|rest| {
        rest.strip_prefix(&format!("{}-", geteuid()))
            .unwrap_or(rest)
    });
    path.is_absolute()
        && digits.is_some_and(|digits| {
            (ID_DIGITS..ID_DIGITS + NAMES).contains(&digits.len()) && id.starts_with(digits)
        })
}

/// Whether `ssh` can use a folder with this path.
fn fits(path: &Path) -> bool {
    let bytes = path.as_os_str().as_bytes();
    bytes.len() <= PATH_BYTES
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(byte))
}

/// Create a folder that only the user can enter. It must be new.
fn make(path: &Path) -> io::Result<()> {
    DirBuilder::new().mode(0o700).create(path)?;
    if is_ours(path) {
        return Ok(());
    }
    let _ = fs::remove_dir(path);
    Err(io::Error::other("the folder is not private"))
}

/// Whether `path` is a folder of the user that nobody else can enter. A link
/// is none.
fn is_ours(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| {
        meta.is_dir() && meta.uid() == geteuid().as_raw() && meta.mode() & 0o777 == 0o700
    })
}

/// Options for a file that only the user can read, and that is no link.
fn private() -> OpenOptions {
    let mut options = File::options();
    options
        .write(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW);
    options
}

/// A number for a file name. Two that are the same are noticed and tried again.
fn random() -> u32 {
    RandomState::new().hash_one(std::process::id()) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    const ID: &str = "0123456789abcdef0123456789abcdef";

    /// A folder with a short path, for profiles whose paths have a chosen
    /// length.
    struct Fixture {
        root: tempfile::TempDir,
        runtime: PathBuf,
        shared: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::Builder::new()
                .prefix("e")
                .rand_bytes(4)
                .tempdir_in("/tmp")
                .unwrap();
            let (runtime, shared) = (root.path().join("run"), root.path().join("tmp"));
            fs::create_dir(&runtime).unwrap();
            fs::create_dir(&shared).unwrap();
            Self {
                root,
                runtime,
                shared,
            }
        }

        /// The own folder of an Instance in a profile whose path has this many
        /// bytes.
        fn instance(&self, bytes: usize) -> PathBuf {
            let mut profile = self.root.path().as_os_str().as_bytes().to_vec();
            while profile.len() < bytes {
                // No single name can be longer than 255 bytes.
                let slash = profile.len().is_multiple_of(100) || profile.ends_with(b"/");
                let first = profile.len() == self.root.path().as_os_str().len();
                profile.push(match first || (slash && !profile.ends_with(b"/")) {
                    true => b'/',
                    false => b'p',
                });
            }
            self.profile(Path::new(std::ffi::OsStr::from_bytes(&profile)))
        }

        fn profile(&self, profile: &Path) -> PathBuf {
            let instance = profile.join("instances").join(ID);
            fs::create_dir_all(instance.join("work")).unwrap();
            instance
        }

        fn folder(&self, instance: &Path) -> Folder {
            Folder::within(
                WorkingFolder::at(instance.join("work")),
                Some(&self.runtime),
                &self.shared,
            )
        }

        /// The name of a folder in the place for all users.
        fn shared_name(&self, digits: usize) -> PathBuf {
            self.shared
                .join(format!("ede-{}-{}", geteuid(), &ID[..digits]))
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    /// C9: the first place that is short and plain is taken, and the others
    /// stay empty.
    #[test]
    fn the_folder_is_the_first_with_a_short_plain_path() {
        for (bytes, inside) in [
            (26, true),
            (27, false),
            (40, false),
            (90, false),
            (200, false),
        ] {
            let fixture = Fixture::new();
            let instance = fixture.instance(bytes);
            let path = fixture.folder(&instance).ready().unwrap();
            assert_eq!(mode(&path), 0o700);
            if inside {
                assert_eq!(path, instance.join("s"));
                assert_eq!(path.as_os_str().len(), PATH_BYTES);
                assert!(!instance.join(NOTE).exists());
            } else {
                assert_eq!(path, fixture.runtime.join("ede-01234567"), "{bytes}");
                assert_eq!(
                    fs::read(instance.join(NOTE)).unwrap(),
                    path.as_os_str().as_bytes()
                );
                assert_eq!(mode(&instance.join(NOTE)), 0o600);
            }
            remove(&instance).unwrap();
            assert!(!path.exists() && !instance.join(NOTE).exists());
            assert!(instance.join("work").exists());
        }
    }

    /// C9: `ssh` puts the path into a command line without quotes, so a blank
    /// or anything else with a meaning there rules a place out.
    #[test]
    fn a_path_that_is_not_plain_is_passed_over() {
        for name in ["a b", "a'b", "a$b", "a(b", "ä", "a~", "a\nb"] {
            let mut fixture = Fixture::new();
            let instance = fixture.profile(&fixture.root.path().join(name));
            assert!(instance.join("s").as_os_str().len() <= PATH_BYTES);
            let path = fixture.folder(&instance).ready().unwrap();
            assert_eq!(path, fixture.runtime.join("ede-01234567"), "{name:?}");
            remove(&instance).unwrap();

            fixture.runtime = fixture.root.path().join(name);
            let path = fixture.folder(&instance).ready().unwrap();
            assert_eq!(path, fixture.shared_name(8), "{name:?}");
            remove(&instance).unwrap();
            assert!(!path.exists());

            fixture.shared = fixture.root.path().join(name);
            let error = fixture.folder(&instance).ready().unwrap_err();
            assert_eq!(error.to_string(), NO_PLACE);
        }
    }

    /// C9: whatever has the name already is not used, and one more digit
    /// makes another name.
    #[test]
    fn only_a_new_folder_is_used_outside_the_profile() {
        let mut fixture = Fixture::new();
        fixture.runtime = fixture.root.path().join("missing");
        let instance = fixture.instance(90);
        fs::create_dir(fixture.shared_name(8)).unwrap();
        fs::set_permissions(fixture.shared_name(8), PermissionsExt::from_mode(0o700)).unwrap();
        symlink(fixture.root.path(), fixture.shared_name(9)).unwrap();
        fs::write(fixture.shared_name(10), "").unwrap();
        let folder = fixture.folder(&instance);
        assert_eq!(folder.ready().unwrap(), fixture.shared_name(11));
        // The same one is used on.
        assert_eq!(folder.ready().unwrap(), fixture.shared_name(11));
        remove(&instance).unwrap();
        for digits in 8..=10 {
            assert!(fixture.shared_name(digits).symlink_metadata().is_ok());
        }

        for digits in 11..=15 {
            fs::create_dir(fixture.shared_name(digits)).unwrap();
        }
        let error = folder.ready().unwrap_err().to_string();
        assert!(
            error.starts_with("No place for ede's ssh files: "),
            "{error}"
        );
        assert!(!instance.join(NOTE).exists());
    }

    /// C9: a folder that went away, or that others can enter, is replaced by a
    /// new one while ede runs.
    #[test]
    fn a_folder_that_was_lost_is_made_anew() {
        for bytes in [26, 90] {
            let fixture = Fixture::new();
            let instance = fixture.instance(bytes);
            let folder = fixture.folder(&instance);
            let first = folder.write(b"Host a\n").unwrap();
            let path = first.path().parent().unwrap().to_owned();
            assert_eq!(fs::read(first.path()).unwrap(), b"Host a\n");
            assert_eq!(mode(first.path()), 0o600);
            let name = first.path().file_name().unwrap().to_str().unwrap();
            assert!(
                name.len() == 9
                    && name.starts_with('c')
                    && name[1..].bytes().all(|byte| byte.is_ascii_hexdigit()),
                "{name}"
            );
            fs::remove_dir_all(&path).unwrap();
            let second = folder.write(b"Host b\n").unwrap();
            assert_eq!(second.path().parent().unwrap(), path);
            // The first file is gone; dropping it is no error and touches no
            // other file.
            drop(first);
            assert!(second.path().exists());
            let gone = second.path().to_owned();
            drop(second);
            assert!(!gone.exists());
        }

        let fixture = Fixture::new();
        let instance = fixture.instance(90);
        let folder = fixture.folder(&instance);
        let first = folder.ready().unwrap();
        for open in [0o755, 0o710, 0o701] {
            fs::set_permissions(&first, PermissionsExt::from_mode(open)).unwrap();
            let next = folder.ready().unwrap();
            assert_ne!(next, first, "{open:o}");
            assert_eq!(mode(&next), 0o700);
            remove(&instance).unwrap();
            assert!(!next.exists());
        }
        fs::remove_dir(&first).unwrap();
        // A link to a folder of the user is no folder of ede's.
        let elsewhere = fixture.root.path().join("elsewhere");
        let next = folder.ready().unwrap();
        fs::rename(&next, &elsewhere).unwrap();
        symlink(&elsewhere, &next).unwrap();
        assert_ne!(folder.ready().unwrap(), next);
    }

    /// C9: only a folder with the name of this Instance's is removed.
    #[test]
    fn nothing_else_is_removed() {
        let fixture = Fixture::new();
        let instance = fixture.instance(90);
        let user = geteuid();
        for name in [
            "ede-0123456",
            "ede-0123456789abcdef",
            "ede-01234568",
            "ede-0123456/",
            "ede-",
            "ede-01234567x",
            "other-01234567",
            &format!("ede-{}-01234567", user.as_raw() + 1),
            &format!("ede-{user}-0123456"),
            &format!("ede-{user}-{user}-01234567"),
        ] {
            let path = fixture.shared.join(name);
            fs::create_dir_all(&path).unwrap();
            fs::set_permissions(&path, PermissionsExt::from_mode(0o700)).unwrap();
            fs::write(instance.join(NOTE), path.as_os_str().as_bytes()).unwrap();
            remove(&instance).unwrap();
            assert!(path.exists(), "{name}");
            assert!(!instance.join(NOTE).exists());
        }
        // The right name, but not a private folder of the user.
        let path = fixture.shared_name(8);
        let note = || fs::write(instance.join(NOTE), path.as_os_str().as_bytes()).unwrap();
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
        note();
        remove(&instance).unwrap();
        assert!(path.exists());
        fs::remove_dir(&path).unwrap();
        let precious = fixture.root.path().join("precious");
        fs::create_dir(&precious).unwrap();
        fs::set_permissions(&precious, PermissionsExt::from_mode(0o700)).unwrap();
        symlink(&precious, &path).unwrap();
        note();
        remove(&instance).unwrap();
        assert!(path.symlink_metadata().is_ok() && precious.exists());
        if user.is_root() {
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap();
            fs::set_permissions(&path, PermissionsExt::from_mode(0o700)).unwrap();
            std::os::unix::fs::chown(&path, Some(12345), None).unwrap();
            note();
            remove(&instance).unwrap();
            assert!(path.exists() && !is_ours(&path));
        }
        // A relative path in the note leads nowhere.
        fs::write(instance.join(NOTE), "ede-01234567").unwrap();
        remove(&instance).unwrap();
    }

    /// Nothing is left behind once ede ends, also by a thread that is about to
    /// ask `ssh`.
    #[test]
    fn a_closed_folder_is_not_created() {
        let fixture = Fixture::new();
        let instance = fixture.instance(26);
        let folder = fixture.folder(&instance);
        let other = folder.clone();
        other.close();
        assert!(folder.write(b"").is_err());
        assert!(!instance.join("s").exists());
        // Without a profile there is no folder either, and nobody waits.
        let unknown = Folder::new(WorkingFolder::default());
        unknown.close();
        assert!(unknown.ready().is_err());
    }
}
