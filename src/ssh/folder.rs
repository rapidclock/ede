//! ede's ssh folder: where the files are that ede generates for `ssh`, and
//! from the first login on the sockets of its connections.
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
use nix::unistd::geteuid;
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    hash::{BuildHasher, RandomState},
    io::{self, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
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

/// A generated file. It is removed when this is dropped.
#[derive(Debug)]
pub(crate) struct Written(PathBuf);

impl Written {
    /// The path for `ssh -F`.
    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Written {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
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
        let folder = self.ready()?;
        for _ in 0..32 {
            let path = folder.join(format!("c{:08x}", random()));
            let mut file = match private().create_new(true).open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            };
            let written = Written(path);
            file.write_all(bytes)?;
            return Ok(written);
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
    if fits(&inside) && make(&inside).is_ok() {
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
