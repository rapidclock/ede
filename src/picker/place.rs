//! Where a file dialog looks: on this computer, or on a server.
//!
//! A server is only asked, never guessed about: whether a name is there is what
//! the server answers for it. Reading a large folder over a connection takes a
//! while, so what was read of a server's folders is kept for the next preview
//! and the next page. [`Place::forget`] has them read again.

use super::Entry;
use crate::{
    document::Cancellation,
    ssh::{
        address::Server,
        connections::{Hold, State},
        files::{self, Files},
    },
};
use std::{
    collections::BTreeMap,
    error,
    ffi::OsStr,
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
};

/// How many entries are read of one folder of a server.
pub(crate) const ENTRIES: usize = 50_000;
/// How many bytes their names have at most.
pub(crate) const NAME_BYTES: usize = 4 * 1024 * 1024;
/// How many folders of a server are kept: the one on screen, and those around
/// it that a typed path names.
const FOLDERS: usize = 4;

/// Where a dialog looks for files.
#[derive(Clone, Debug, Default)]
pub(crate) enum Place {
    #[default]
    Here,
    Server(Arc<Remote>),
}

/// A server that a dialog looks at. The connection stays as long as the dialog
/// has this.
#[derive(Debug)]
pub(crate) struct Remote {
    hold: Hold,
    /// The folder that a login starts in, once the server has said it.
    home: OnceLock<PathBuf>,
    /// The folders read last, the newest at the end.
    folders: Mutex<Vec<Arc<Folder>>>,
}

/// What a server listed for one folder.
#[derive(Debug)]
struct Folder {
    path: PathBuf,
    /// The entries, and whether each is a folder or a regular file.
    entries: BTreeMap<Entry, bool>,
    /// The folder has no more than these.
    is_all: bool,
}

/// What a path leads to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Kind {
    Folder,
    File,
    Other,
}

/// There is no connection to the server. The text says why, and is about no
/// path.
#[derive(Debug)]
pub(super) struct NoConnection(String);

impl fmt::Display for NoConnection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl error::Error for NoConnection {}

impl NoConnection {
    pub(super) fn is(error: &io::Error) -> bool {
        error.get_ref().is_some_and(|error| error.is::<Self>())
    }
}

impl Place {
    /// The files of this server.
    pub(crate) fn server(hold: Hold) -> Self {
        Self::Server(Arc::new(Remote {
            hold,
            home: OnceLock::new(),
            folders: Mutex::default(),
        }))
    }

    pub(crate) fn hold(&self) -> Option<&Hold> {
        match self {
            Self::Here => None,
            Self::Server(remote) => Some(&remote.hold),
        }
    }

    pub(crate) fn remote(&self) -> Option<&Remote> {
        match self {
            Self::Here => None,
            Self::Server(remote) => Some(remote),
        }
    }

    /// Whether these are the files of `server`, or of this computer when that
    /// is `None`.
    pub(crate) fn is_of(&self, server: Option<&Server>) -> bool {
        match (self.hold(), server) {
            (None, None) => true,
            (Some(hold), Some(server)) => hold.server().has_same_login(server),
            _ => false,
        }
    }

    /// The home folder, as far as that is known without a wait.
    pub(super) fn known_home(&self) -> io::Result<PathBuf> {
        match self {
            Self::Here => home_here(),
            Self::Server(remote) => remote.home.get().cloned().ok_or_else(no_home),
        }
    }

    /// Read the folders of a server again when they are needed next.
    pub(super) fn forget(&self) {
        if let Self::Server(remote) = self {
            remote.folders().clear();
        }
    }

    /// The means to look there. Waits for a login that goes on, and for a
    /// connection that dropped.
    pub(super) fn at<'a>(&'a self, cancel: &'a Cancellation) -> io::Result<At<'a>> {
        let server = match self {
            Self::Here => None,
            Self::Server(remote) => {
                let files = remote.hold.wait(&|| cancel.is_cancelled());
                let files = files.map_err(|text| io::Error::other(NoConnection(text)))?;
                Some((&**remote, files.ok_or(io::ErrorKind::Interrupted)?))
            }
        };
        Ok(At { server, cancel })
    }
}

impl Remote {
    fn folders(&self) -> MutexGuard<'_, Vec<Arc<Folder>>> {
        self.folders.lock().unwrap_or_else(|lock| lock.into_inner())
    }

    /// What the dialog says while there is no connection yet, or none any more.
    pub(crate) fn waits_for(&self) -> Option<String> {
        match self.hold.state() {
            State::LoggingIn => Some(format!("Connecting to {}…", self.name())),
            State::Away(away) => Some(away.waits(self.name())),
            _ => None,
        }
    }

    /// `USER@HOST[:PORT]` as `ssh` reports them, once ede is logged in.
    pub(crate) fn address(&self) -> Option<String> {
        match self.hold.state() {
            State::LoggedIn(_, account) => Some(account.address.clone()),
            _ => None,
        }
    }

    pub(crate) fn name(&self) -> &str {
        &self.hold.server().name
    }
}

fn no_home() -> io::Error {
    io::Error::other("Home directory is unavailable")
}

fn home_here() -> io::Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(no_home)
}

/// Where a request looks, for as long as nobody cancels it.
pub(super) struct At<'a> {
    server: Option<(&'a Remote, Files)>,
    pub(super) cancel: &'a Cancellation,
}

fn failure(error: files::Error) -> io::Error {
    let kind = match error {
        files::Error::Here(error) => return error,
        files::Error::NoSuchFile => io::ErrorKind::NotFound,
        files::Error::Denied => io::ErrorKind::PermissionDenied,
        files::Error::Stopped => io::ErrorKind::Interrupted,
        files::Error::Refused(_) | files::Error::Gone => io::ErrorKind::Other,
    };
    io::Error::new(kind, error.to_string())
}

impl<'a> At<'a> {
    #[cfg(test)]
    pub(super) fn here(cancel: &'a Cancellation) -> Self {
        Self {
            server: None,
            cancel,
        }
    }

    pub(super) fn is_remote(&self) -> bool {
        self.server.is_some()
    }

    /// Whether the connection to the server has ended meanwhile.
    pub(super) fn is_gone(&self) -> bool {
        self.server
            .as_ref()
            .is_some_and(|(_, files)| files.are_gone())
    }

    fn stop(&self) -> impl Fn() -> bool {
        || self.cancel.is_cancelled()
    }

    pub(super) fn check(&self) -> io::Result<()> {
        if self.cancel.is_cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    }

    /// What `path` leads to.
    pub(super) fn kind(&self, path: &Path) -> io::Result<Kind> {
        let (is_folder, is_file) = match &self.server {
            None => {
                let found = fs::metadata(path)?;
                (found.is_dir(), found.is_file())
            }
            Some((_, files)) => {
                let found = files.look_through(path, &self.stop()).map_err(failure)?;
                (found.is_folder(), found.is_file())
            }
        };
        Ok(match (is_folder, is_file) {
            (true, _) => Kind::Folder,
            (_, true) => Kind::File,
            _ => Kind::Other,
        })
    }

    /// The full path that `path` leads to on the server.
    pub(super) fn resolve(&self, path: &Path) -> io::Result<PathBuf> {
        match &self.server {
            None => Ok(path.to_owned()),
            Some((_, files)) => files.resolve(path, &self.stop()).map_err(failure),
        }
    }

    /// Succeeds when there is something of this name, also a link that leads
    /// nowhere.
    pub(super) fn find(&self, path: &Path) -> io::Result<()> {
        match &self.server {
            None => fs::symlink_metadata(path).map(drop),
            Some((_, files)) => files.look(path, &self.stop()).map(drop).map_err(failure),
        }
    }

    /// Whether the entries of a folder can be read.
    pub(super) fn can_list(&self, path: &Path) -> io::Result<()> {
        self.check()?;
        match &self.server {
            None => fs::read_dir(path).map(drop),
            Some((remote, files)) => self.folder(remote, files, path).map(drop),
        }
    }

    /// Whether a folder can be listed. Unlike [`Self::can_list`] this reads no
    /// more of a server's folder than its beginning.
    pub(super) fn can_open(&self, path: &Path) -> io::Result<()> {
        self.check()?;
        match &self.server {
            None => fs::read_dir(path).map(drop),
            Some((_, files)) => files
                .list(path, &mut |_| false, &self.stop())
                .map_err(failure),
        }
    }

    /// Whether a path can go through this folder. ede can not enter one of this
    /// computer that it can not list.
    pub(super) fn can_enter(&self, path: &Path) -> io::Result<()> {
        if self.server.is_none() {
            return self.can_list(path);
        }
        match self.kind(path)? {
            Kind::Folder => Ok(()),
            _ => Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "Not a directory",
            )),
        }
    }

    pub(super) fn home(&self) -> io::Result<PathBuf> {
        let Some((remote, files)) = &self.server else {
            return home_here();
        };
        if let Some(home) = remote.home.get() {
            return Ok(home.clone());
        }
        let home = files.home(&self.stop()).map_err(failure)?;
        Ok(remote.home.get_or_init(|| home).clone())
    }

    /// The folder that has this one. Its usual spelling is kept when that is
    /// the same folder.
    pub(super) fn parent(&self, folder: &Path) -> io::Result<PathBuf> {
        let Some((_, files)) = &self.server else {
            return super::path::native_parent(folder);
        };
        let resolve = |path: &Path| files.resolve(path, &self.stop()).map_err(failure);
        let parent = resolve(&folder.join(".."))?;
        match folder.parent() {
            Some(usual) if resolve(usual).is_ok_and(|usual| usual == parent) => Ok(usual.into()),
            _ => Ok(parent),
        }
    }

    /// The entry that `path` in `folder` leads to, where a file system takes
    /// several spellings of a name for one.
    pub(super) fn spelling(&self, folder: &Path, path: &Path, name: &str) -> io::Result<Entry> {
        let Some((remote, files)) = &self.server else {
            return super::path::equivalent_entry(folder, path, name, self.cancel);
        };
        let folded = name.to_lowercase();
        let folder = self.folder(remote, files, folder)?;
        let mut names = folder.entries.keys();
        let is_it = |entry: &&Entry| {
            let name = entry.name.to_str();
            name.is_some_and(|name| name.to_lowercase() == folded)
        };
        let entry = names.find(is_it).cloned();
        entry.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Entry disappeared"))
    }

    /// Give each entry of a folder whose name is wanted to `take`, with the
    /// means to say whether it can be opened. How many there are, when these
    /// are not all of the folder.
    pub(super) fn each(
        &self,
        path: &Path,
        is_wanted: impl Fn(&OsStr) -> bool,
        mut take: impl FnMut(Entry, &dyn Fn() -> bool),
    ) -> io::Result<Option<usize>> {
        let Some((remote, files)) = &self.server else {
            for entry in fs::read_dir(path)? {
                self.check()?;
                let entry = entry?;
                let name = entry.file_name();
                if !is_wanted(&name) {
                    continue;
                }
                let kind = entry.file_type()?;
                // Keep broken links selectable so activation can report the attempted path.
                let is_folder = kind.is_dir()
                    || (kind.is_symlink()
                        && fs::metadata(entry.path()).is_ok_and(|metadata| metadata.is_dir()));
                let file = !is_folder;
                take(Entry { file, name }, &|| can_open(&entry.path()));
            }
            return Ok(None);
        };
        let folder = self.folder(remote, files, path)?;
        for (entry, can_open) in &folder.entries {
            if is_wanted(&entry.name) {
                take(entry.clone(), &|| *can_open);
            }
        }
        Ok((!folder.is_all).then_some(folder.entries.len()))
    }

    /// A folder of a server, read now or a short time ago.
    fn folder(&self, remote: &Remote, files: &Files, path: &Path) -> io::Result<Arc<Folder>> {
        let mut folders = remote.folders();
        if let Some(place) = folders.iter().position(|folder| folder.path == path) {
            let folder = folders.remove(place);
            folders.push(folder.clone());
            return Ok(folder);
        }
        drop(folders);
        let folder = Arc::new(self.read(files, path)?);
        let mut folders = remote.folders();
        if folders.len() == FOLDERS {
            folders.remove(0);
        }
        folders.push(folder.clone());
        Ok(folder)
    }

    fn read(&self, files: &Files, path: &Path) -> io::Result<Folder> {
        let mut names = Vec::new();
        let mut bytes = 0;
        let mut is_all = true;
        let mut take = |name: files::Name| {
            bytes += name.name.len();
            is_all = names.len() < ENTRIES && bytes <= NAME_BYTES;
            if is_all {
                let is_known = name.attributes.mode.is_some() && !name.attributes.is_link();
                names.push((name.name, is_known.then_some(name.attributes)));
            }
            is_all
        };
        files.list(path, &mut take, &self.stop()).map_err(failure)?;
        // The listing says nothing about where a link leads to.
        let asked: Vec<usize> = (0..names.len())
            .filter(|place| names[*place].1.is_none())
            .collect();
        let paths: Vec<_> = asked.iter().map(|at| path.join(&names[*at].0)).collect();
        let mut found = |place: usize, found: Result<_, _>| names[asked[place]].1 = found.ok();
        files
            .look_through_all(&paths, &mut found, &self.stop())
            .map_err(failure)?;
        let entries = names.into_iter().map(|(name, attributes)| {
            let is_folder = attributes.is_some_and(|found| found.is_folder());
            let is_file = attributes.is_some_and(|found| found.is_file());
            let file = !is_folder;
            (Entry { file, name }, is_folder || is_file)
        });
        Ok(Folder {
            path: path.to_owned(),
            entries: entries.collect(),
            is_all,
        })
    }
}

fn can_open(path: &Path) -> bool {
    fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() || metadata.is_dir() && fs::read_dir(path).is_ok())
}
