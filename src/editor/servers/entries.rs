//! New File, New Folder and Rename in the folder of a session on a server.
//!
//! On this computer [`shared`](crate::editor::shared) does these at once. A
//! server can take its time, so here each of them goes on in steps while the
//! user works, and the panel gets its answer at the end.
//!
//! Something new is made with one request. A rename takes more, as the tabs of
//! every window have to go with it:
//!
//! 1. The server says where the paths of the tabs lead to.
//! 2. Nothing in the entry may be saving. The lock for saves on servers is held
//!    from here to the end, so that no save in any window comes to its last
//!    steps in between, and this window begins no save on the server.
//! 3. The server renames the entry, and replaces nothing.
//! 4. The tabs follow. When they can not, the server renames the entry back.
//!
//! All of it needs a connection. Without one it is refused at once, and nothing
//! is ever done later by itself. When a connection ends between the last request
//! and its answer, nobody knows whether that was done. Then ede looks once the
//! server is back, and says what it found. It changes nothing on the server
//! then: others can have worked with the new name in the meantime.

use super::{Task, *};
use crate::{
    editor::shared::{
        EntryKind, EntryRequest, MOVED, ROOT_STAYS, ServerAnswer, leads_back, left_behind,
        not_followed, shown, single_component, wait_for_save,
    },
    recovery::{
        ServerSaves,
        catalog::registry::{Renamed, Resolved, Spellings},
        profile::settle_first,
    },
    ssh::files::{Attributes, Error as Failure, Step, Stop},
};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
};
use unicode_segmentation::UnicodeSegmentation;

/// How often the server is asked about paths that came up since it was asked.
pub(super) const LOOKS: u8 = 3;
/// How many entries of a folder are listed to find out how a name is written.
pub(super) const LISTED: usize = if cfg!(test) { 200 } else { 100_000 };

/// One of these that goes on.
pub(super) struct Entry {
    pub(super) order: Order,
    stage: Stage,
}

/// What the user wants.
pub(super) struct Order {
    /// The number of the panel's request.
    id: u64,
    pub(super) server: Server,
    /// Its opened folder.
    root: PathBuf,
    /// Where the folder of the entry was when the user was asked.
    location: Option<PathBuf>,
    what: What,
    /// Whether the connection ended before the answer.
    was_lost: bool,
}

#[derive(Clone)]
enum What {
    New(PathBuf),
    Rename { from: PathBuf, to: PathBuf },
}

enum Stage {
    Making(Task<Made>),
    /// The server says where the paths lead to. It was asked this often.
    Looking(u8, Looking),
    /// The next steps wait until no save on a server is at its last ones.
    Waiting(u8, Places),
    Renaming(Plan, ServerSaves, Task<Ended>),
    /// The tabs could not follow, for this reason.
    GoingBack(io::Error, ServerSaves, Task<Ended>),
    /// Nobody knows whether the last request was done. The server is not back.
    Unclear(Asked),
    /// The server says it.
    Checking(Asked, Option<ServerSaves>, Task<Found>),
}

/// The last request, which had no answer.
enum Asked {
    /// To make what has this path.
    New(PathBuf),
    Rename(Plan),
}

/// Something new, with the path that it really has.
struct Made {
    path: PathBuf,
    ended: Ended,
}

/// How a request to change something ended.
enum Ended {
    Done,
    /// Nothing has changed.
    Refused(String),
    /// The connection ended before the answer.
    Lost,
}

/// What the server says about a request that had no answer.
enum Found {
    Done,
    NotDone,
    /// It does not tell, for this reason.
    Unknown(String),
    /// The connection ended again.
    Lost,
}

/// What the server said about an entry and the paths that may lead into it.
pub(super) struct Places {
    is_link: bool,
    pub(super) asked: HashSet<PathBuf>,
    /// Where each of these, and every folder above one of them, leads to.
    pub(super) leads_to: Arc<HashMap<PathBuf, PathBuf>>,
}

/// The server says that.
pub(super) type Looking = Task<Result<Places, String>>;

/// A rename that nothing speaks against.
struct Plan {
    renamed: Renamed,
    /// What the tabs of every window have for the entry, each with what takes
    /// its place.
    spellings: Spellings,
    /// The old and the new name, in the folder that they really are in.
    from: PathBuf,
    to: PathBuf,
}

enum Planned {
    Yes(Plan),
    /// There are paths that the server was not asked about.
    NotYet,
}

impl Entry {
    fn stop(self) {
        match self.stage {
            Stage::Making(task) => task.stop(),
            Stage::Looking(_, task) => task.stop(),
            Stage::Renaming(_, _, task) | Stage::GoingBack(_, _, task) => task.stop(),
            Stage::Checking(_, _, task) => task.stop(),
            Stage::Waiting(..) | Stage::Unclear(_) => {}
        }
    }

    /// Whether it waits until it can take the lock.
    #[cfg(test)]
    pub(super) fn waits_for_lock(&self) -> bool {
        matches!(self.stage, Stage::Waiting(..))
    }

    /// Whether a save on `server` that begins now could go to a path that is
    /// about to change.
    fn holds_saves(&self, server: &Server) -> bool {
        let renames = match &self.stage {
            Stage::Renaming(..) | Stage::GoingBack(..) => true,
            Stage::Unclear(asked) | Stage::Checking(asked, ..) => {
                matches!(asked, Asked::Rename(_))
            }
            Stage::Making(_) | Stage::Looking(..) | Stage::Waiting(..) => false,
        };
        renames && self.order.server.has_same_login(server)
    }

    /// What the program has to wait for before it ends, if anything.
    fn unfinished(&self) -> Option<String> {
        match (&self.order.what, &self.stage) {
            (_, Stage::Looking(..) | Stage::Waiting(..) | Stage::Unclear(_)) => None,
            (What::New(path), _) => Some(format!("the new {}", name_of(path))),
            (What::Rename { from, .. }, _) => Some(format!("the rename of {}", name_of(from))),
        }
    }
}

impl Servers {
    /// Whether saves on this server wait because something there gets another
    /// name.
    pub(in crate::editor) fn renames_on(&self, server: &Server) -> bool {
        self.entries.iter().any(|entry| entry.holds_saves(server))
    }

    /// What the program has to wait for before it ends, if anything.
    pub(in crate::editor) fn unfinished(&self) -> Option<String> {
        self.entries.iter().find_map(Entry::unfinished)
    }

    /// Stop what goes on in the folders of servers.
    pub(super) fn stop_entries(entries: Vec<Entry>) {
        entries.into_iter().for_each(Entry::stop);
    }
}

fn name_of(path: &Path) -> String {
    shown(path.file_name().unwrap_or_default())
}

/// Why nothing in the folder of a session on `server` can be changed now.
pub(crate) fn refused_without_connection(server: &str) -> String {
    format!("Not connected to {server}")
}

/// Why the server did not do something with an entry.
fn reason(error: &Failure, server: &str) -> String {
    match error {
        Failure::NoSuchFile => "The folder no longer exists.".into(),
        Failure::Denied => "Permission denied.".into(),
        Failure::Refused(text) => format!("{server}: {text}"),
        Failure::Gone | Failure::Stopped => refused_without_connection(server),
        Failure::Here(error) => error.to_string(),
    }
}

fn already_there(path: &Path) -> String {
    format!("{} already exists.", name_of(path))
}

/// The end of a request that changes something. One that nobody waits for any
/// more could still be done, so that nobody knows.
fn ended(result: Result<(), Failure>) -> Result<Ended, Failure> {
    match result {
        Ok(()) => Ok(Ended::Done),
        Err(Failure::Gone | Failure::Stopped) => Ok(Ended::Lost),
        Err(error) => Err(error),
    }
}

/// Whether the folder at `real` is the one that the user was told. When the
/// panel did not know that, it has to be in the opened folder `root`.
fn is_as_told(real: &Path, told: Option<&Path>, root: Option<&Path>) -> bool {
    match told {
        Some(told) => real.as_os_str() == told.as_os_str(),
        None => root.is_some_and(|root| real.starts_with(root)),
    }
}

/// Make an empty file or folder.
fn make(
    files: &Files,
    path: &Path,
    directory: bool,
    told: Option<&Path>,
    root: &Path,
    stop: Stop,
) -> Made {
    let refused = |reason: String| Made {
        path: path.to_owned(),
        ended: Ended::Refused(reason),
    };
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return refused("Invalid name.".into());
    };
    let server = files.server();
    let place = files.resolve(folder, stop).and_then(|real| {
        let root = match told {
            Some(_) => None,
            None => Some(files.resolve(root, stop)?),
        };
        Ok((real, root))
    });
    let (folder, root) = match place {
        Ok(place) => place,
        Err(error) => return refused(reason(&error, server)),
    };
    if !is_as_told(&folder, told, root.as_deref()) {
        return refused(MOVED.into());
    }
    let path = folder.join(name);
    // After an answer that got lost, what is there has to be what ede made.
    match files.look(&path, stop) {
        Err(Failure::NoSuchFile) => {}
        Ok(_) => return refused(already_there(&path)),
        Err(error) => return refused(reason(&error, server)),
    }
    let made = if directory {
        files.make_folder(&path, 0o777, stop)
    } else {
        files.make_file(&path, 0o666, stop)
    };
    let ended = ended(made).unwrap_or_else(|error| {
        // Servers do not say that the name is taken.
        let is_taken = files.look(&path, stop).is_ok();
        Ended::Refused(if is_taken {
            already_there(&path)
        } else {
            reason(&error, server)
        })
    });
    Made { path, ended }
}

/// Where `asked`, and every folder above one of them, leads to, and what `from`
/// is.
fn look(files: &Files, from: &Path, asked: HashSet<PathBuf>, stop: Stop) -> Result<Places, String> {
    let failed = |error: Failure| match error {
        Failure::NoSuchFile => format!("{} no longer exists.", name_of(from)),
        error => reason(&error, files.server()),
    };
    let entry = files.look(from, stop).map_err(failed)?;
    let all: HashSet<&Path> = asked.iter().flat_map(|path| path.ancestors()).collect();
    let all: Vec<PathBuf> = all.into_iter().map(Path::to_owned).collect();
    let mut leads_to = HashMap::new();
    let mut found = |at: usize, real: Result<PathBuf, Failure>| {
        // What does not exist leads nowhere.
        if let Ok(real) = real {
            leads_to.insert(all[at].clone(), real);
        }
    };
    let result = files.resolve_all(&all, &mut found, stop);
    result.map_err(failed)?;
    let real = from.parent().and_then(|folder| leads_to.get(folder));
    let real = real.and_then(|folder| Some(folder.join(from.file_name()?)));
    if let Some(real) = real {
        let is_one = &mut |one: &Path, other: &Path| is_one_entry(files, one, other, stop);
        use_listed_names(&real, &mut leads_to, is_one).map_err(failed)?;
    }
    Ok(Places {
        is_link: entry.is_link(),
        asked,
        leads_to: Arc::new(leads_to),
    })
}

/// A server can take two names for the same, as a Mac does with other capitals and
/// with a letter whose accent is a character of its own. It says that each leads to
/// itself. Give what leads to the entry `real`, or into it, the names that `real`
/// has. `is_one` tells whether two paths are of one entry.
fn use_listed_names(
    real: &Path,
    leads_to: &mut HashMap<PathBuf, PathBuf>,
    is_one: &mut dyn FnMut(&Path, &Path) -> Result<bool, Failure>,
) -> Result<(), Failure> {
    let mut known = HashMap::new();
    for path in leads_to.values_mut() {
        let names: Vec<_> = path.iter().map(OsStr::to_owned).collect();
        let mut listed = PathBuf::new();
        let mut at = 0;
        for (name, other) in real.iter().zip(&names) {
            if name != other {
                if !can_be_same(name, other) {
                    break;
                }
                let (one, other) = (listed.join(name), listed.join(other));
                let is_same = match known.get(&other) {
                    Some(is_same) => *is_same,
                    None => {
                        let is_same = is_one(&one, &other)?;
                        known.insert(other, is_same);
                        is_same
                    }
                };
                if !is_same {
                    break;
                }
            }
            listed.push(name);
            at += 1;
        }
        listed.extend(&names[at..]);
        *path = listed;
    }
    Ok(())
}

/// Whether some server can take these two names for the same: letter by letter they
/// differ in capitals, or one has an accent as a character of its own.
fn can_be_same(one: &OsStr, other: &OsStr) -> bool {
    let (Some(one), Some(other)) = (one.to_str(), other.to_str()) else {
        return false;
    };
    let (mut one, mut other) = (one.graphemes(true), other.graphemes(true));
    loop {
        let (one, other) = match (one.next(), other.next()) {
            (None, None) => return true,
            (Some(one), Some(other)) => (one, other),
            _ => return false,
        };
        let is_apart = |text: &str| text.chars().nth(1).is_some();
        let is_accent = !one.is_ascii() && !other.is_ascii() && (is_apart(one) || is_apart(other));
        if !is_accent && one.to_lowercase() != other.to_lowercase() {
            return false;
        }
    }
}

/// Whether both paths are of one entry: the server says the same about both, and the
/// folder lists only one of them. The user can have typed either.
fn is_one_entry(files: &Files, one: &Path, other: &Path, stop: Stop) -> Result<bool, Failure> {
    files.step(Step::OtherName)?;
    let there = match files.look(other, stop) {
        Err(Failure::NoSuchFile) => return Ok(false),
        there => there?,
    };
    let here = files.look(one, stop)?;
    let facts = |entry: &Attributes| {
        let changed = entry.times.map(|(_, changed)| changed);
        (entry.size, entry.owner, entry.mode, changed)
    };
    if facts(&here) != facts(&there) {
        return Ok(false);
    }
    files.step(Step::Listed)?;
    let (one, other) = listed(files, one, other, stop)?;
    Ok(one != other)
}

/// Whether two names differ in nothing but capital letters.
fn is_respelled(from: &Path, to: &Path) -> bool {
    let plain = |path: &Path| Some(path.file_name()?.to_string_lossy().to_lowercase());
    from.file_name() != to.file_name() && plain(from) == plain(to)
}

/// Which of these two names the folder that they are in lists, letter by letter.
/// The lock for saves is held meanwhile, so this ends at some length.
fn listed(files: &Files, one: &Path, other: &Path, stop: Stop) -> Result<(bool, bool), Failure> {
    let (mut found, mut count) = ((false, false), 0);
    let folder = one.parent().unwrap_or(Path::new("/"));
    let mut each = |entry: files::Name| {
        found.0 |= Some(entry.name.as_os_str()) == one.file_name();
        found.1 |= Some(entry.name.as_os_str()) == other.file_name();
        count += 1;
        found != (true, true) && count < LISTED
    };
    files.list(folder, &mut each, stop)?;
    if count == LISTED {
        return Err(Failure::Refused(format!(
            "{} has too many entries to look for a name in capitals.",
            name_of(folder)
        )));
    }
    Ok(found)
}

/// Give the entry `from` the path `to`, which is in the same folder. Nothing is
/// replaced.
fn rename(files: &Files, from: &Path, to: &Path, stop: Stop) -> Ended {
    let taken = || Ended::Refused(already_there(to));
    let refused = |error: &Failure| {
        Ended::Refused(match error {
            Failure::NoSuchFile => format!("{} no longer exists.", name_of(from)),
            error => reason(error, files.server()),
        })
    };
    let there = files.step(Step::Look).and_then(|()| files.look(to, stop));
    match there {
        Err(Failure::NoSuchFile) => {}
        Err(error) => return refused(&error),
        // A server that takes both names for the same has only one of them. The
        // plain rename makes a link of the new name and removes the old one,
        // which fails there.
        Ok(_) if is_respelled(from, to) => {
            let names = files.step(Step::LookAgain);
            return match names.and_then(|()| listed(files, from, to, stop)) {
                Err(error) => refused(&error),
                Ok((_, true) | (false, _)) => taken(),
                Ok((true, false)) => match files.can_replace() {
                    Ok(true) => {
                        ended(files.respell(from, to, stop)).unwrap_or_else(|error| refused(&error))
                    }
                    Ok(false) => Ended::Refused(format!(
                        "{} cannot change only the capitals of a name",
                        files.server()
                    )),
                    Err(error) => refused(&error),
                },
            };
        }
        Ok(_) => return taken(),
    }
    ended(files.rename(from, to, stop)).unwrap_or_else(|error| {
        // Servers do not say that the name is taken.
        if files.look(to, stop).is_ok() {
            taken()
        } else {
            refused(&error)
        }
    })
}

/// Whether a request that had no answer was done.
fn check(files: &Files, asked: &Question, stop: Stop) -> Found {
    let is_there = |path: &Path| match files.look(path, stop) {
        Ok(_) => Ok(true),
        Err(Failure::NoSuchFile) => Ok(false),
        Err(error) => Err(error),
    };
    let (from, to) = match asked {
        Question::IsThere(path) => (None, path),
        Question::IsRenamed(from, to) => (Some(from), to),
    };
    let names = match from {
        None => is_there(to).map(|is_there| (!is_there, is_there)),
        // A server that takes both names for the same finds each of them.
        Some(from) if is_respelled(from, to) => listed(files, from, to, stop),
        Some(from) => is_there(from).and_then(|old| Ok((old, is_there(to)?))),
    };
    let old = from.map(|from| name_of(from)).unwrap_or_default();
    let new = name_of(to);
    match names {
        Ok((false, true)) => Found::Done,
        Ok((true, false)) => Found::NotDone,
        // Others work there too.
        Ok((true, true)) => Found::Unknown(format!("both {old} and {new} exist.")),
        Ok((false, false)) => Found::Unknown(format!("neither {old} nor {new} exists.")),
        Err(Failure::Gone | Failure::Stopped) => Found::Lost,
        Err(error) => Found::Unknown(reason(&error, files.server())),
    }
}

enum Question {
    IsThere(PathBuf),
    IsRenamed(PathBuf, PathBuf),
}

impl Asked {
    fn question(&self) -> Question {
        match self {
            Self::New(path) => Question::IsThere(path.clone()),
            Self::Rename(plan) => Question::IsRenamed(plan.from.clone(), plan.to.clone()),
        }
    }
}

impl Coordinator {
    /// The panel asks for something new, or for another name, on a server.
    pub(in crate::editor) fn entry_on_server(&mut self, request: EntryRequest) {
        let id = request.id;
        match self.begin_entry(request) {
            Ok(entry) => self.servers.entries.push(entry),
            Err(reason) => self.event(Event::FolderEntry(id, Err(reason))),
        }
    }

    fn begin_entry(&self, request: EntryRequest) -> Result<Entry, String> {
        let EntryRequest {
            id,
            kind,
            server,
            location,
        } = request;
        let server = server.ok_or("No server")?;
        let files = self.files_now(&server)?;
        let root = self.session_row().and_then(|row| row.folder);
        let root = root.ok_or("No folder is open.")?;
        let failed = |error: io::Error| error.to_string();
        let (what, stage) = match kind {
            EntryKind::Create {
                folder,
                name,
                directory,
            } => {
                if !single_component(&name) {
                    return Err("Invalid name.".into());
                }
                let path = folder.join(name);
                let (new, told, root) = (path.clone(), location.clone(), root.clone());
                let task = Task::start(move |cancel| {
                    let stop: Stop = &|| cancel.is_cancelled();
                    let told = told.as_deref();
                    Ok(make(&files, &new, directory, told, &root, stop))
                });
                let stage = Stage::Making(task.map_err(failed)?);
                (What::New(path), stage)
            }
            EntryKind::Rename { from, name } => {
                if !single_component(&name) {
                    return Err("Invalid name.".into());
                }
                let folder = from.parent().filter(|_| from != root);
                let to = folder.ok_or(ROOT_STAYS)?.join(name);
                let asked = self.paths_there(&server, &from, &root)?;
                let stage = Stage::Looking(1, look_for(files, &from, asked)?);
                (What::Rename { from, to }, stage)
            }
        };
        let order = Order {
            id,
            server,
            root,
            location,
            what,
            was_lost: false,
        };
        Ok(Entry { order, stage })
    }

    /// The files of a server that ede is connected to at this moment.
    pub(super) fn files_now(&self, server: &Server) -> Result<Files, String> {
        match self.servers.state(server) {
            State::LoggedIn(files, _) => Ok(files),
            _ => Err(refused_without_connection(&server.name)),
        }
    }

    /// The path of every tab of this window that has a file of `server`.
    pub(super) fn tabs_there(&self, server: &Server) -> Vec<(TabId, PathBuf)> {
        let tabs = self.tabs.iter();
        tabs.filter_map(|tab| Some((tab.id, self.path_on(tab, Some(server))?)))
            .collect()
    }

    /// The paths on `server` that a rename or a deletion of `from` can matter to.
    pub(super) fn paths_there(
        &self,
        server: &Server,
        from: &Path,
        root: &Path,
    ) -> Result<HashSet<PathBuf>, String> {
        let mut paths = HashSet::from([from.to_owned(), root.to_owned()]);
        paths.extend(self.tabs_there(server).into_iter().map(|(_, path)| path));
        paths.extend(self.save_destinations(Some(server)));
        if let Some(shared) = &self.shared {
            let server = server.clone();
            let known = shared
                .profile()
                .call(move |registry| registry.paths_on(&server));
            paths.extend(known.map_err(|error| error.to_string())?);
        }
        Ok(paths)
    }

    /// Go on with what was asked for in the folders of servers.
    pub(super) fn poll_entries(&mut self) -> Result<bool, Error> {
        let mut changed = false;
        let mut at = 0;
        while at < self.servers.entries.len() {
            // The others stay where everybody sees them.
            let Entry { mut order, stage } = self.servers.entries.remove(at);
            if let Some(stage) = self.go_on_with_entry(&mut order, stage) {
                self.servers.entries.insert(at, Entry { order, stage });
                at += 1;
            } else {
                changed = true;
            }
        }
        if changed {
            // Saves can have waited for it.
            self.start_next_save()?;
            self.release_servers();
        }
        Ok(changed)
    }

    /// The next step of this one. Nothing when it has ended.
    fn go_on_with_entry(&mut self, order: &mut Order, stage: Stage) -> Option<Stage> {
        let next = match stage {
            Stage::Making(mut task) => {
                let Some(made) = task.result() else {
                    return Some(Stage::Making(task));
                };
                let Made { path, ended } = match made {
                    Ok(made) => made,
                    Err(error) => return self.refuse_entry(order, error.to_string()),
                };
                match ended {
                    Ended::Done => return self.is_made(order),
                    Ended::Refused(reason) => return self.refuse_entry(order, reason),
                    Ended::Lost => {
                        order.was_lost = true;
                        self.lost_entry(order);
                        Stage::Unclear(Asked::New(path))
                    }
                }
            }
            Stage::Looking(looks, mut task) => match task.result() {
                None => Stage::Looking(looks, task),
                Some(Err(error)) => return self.refuse_entry(order, error.to_string()),
                Some(Ok(Err(reason))) => return self.refuse_entry(order, reason),
                Some(Ok(Ok(places))) => Stage::Waiting(looks, places),
            },
            Stage::Waiting(looks, places) => match self.begin_rename(order, looks, places) {
                Ok(stage) => stage,
                Err(reason) => return self.refuse_entry(order, reason),
            },
            Stage::Renaming(plan, lock, mut task) => match task.result() {
                None => Stage::Renaming(plan, lock, task),
                Some(Ok(Ended::Done)) => self.is_renamed(order, plan, Some(lock))?,
                Some(Ok(Ended::Refused(reason))) => return self.refuse_entry(order, reason),
                Some(Ok(Ended::Lost)) => {
                    order.was_lost = true;
                    self.lost_entry(order);
                    Stage::Unclear(Asked::Rename(plan))
                }
                Some(Err(error)) => return self.refuse_entry(order, error.to_string()),
            },
            Stage::GoingBack(error, lock, mut task) => match task.result() {
                None => Stage::GoingBack(error, lock, task),
                Some(result) => {
                    let What::Rename { from, to } = &order.what else {
                        return None;
                    };
                    let name = |path: &Path| path.file_name().unwrap_or_default().to_owned();
                    let reason = match result {
                        Ok(Ended::Done) => not_followed(&error, &name(from), &name(to)),
                        Ok(Ended::Lost) => format!(
                            "Open tabs could not follow the rename of {}. Connection to {} \
                             lost while ede renamed it back: it is {} or {} there.",
                            name_of(from),
                            order.server.name,
                            name_of(from),
                            name_of(to),
                        ),
                        _ => left_behind(&error),
                    };
                    return self.refuse_entry(order, reason);
                }
            },
            Stage::Unclear(asked) => self.ask_again(order, asked),
            Stage::Checking(asked, lock, mut task) => match (task.result(), asked) {
                (None, asked) => Stage::Checking(asked, lock, task),
                (Some(Ok(Found::Lost)), asked) => Stage::Unclear(asked),
                (Some(Ok(Found::Done)), Asked::New(_)) => return self.is_made(order),
                (Some(Ok(Found::Done)), Asked::Rename(plan)) => {
                    self.is_renamed(order, plan, lock)?
                }
                (Some(Ok(Found::NotDone)), _) => {
                    let text = match &order.what {
                        What::New(path) => format!("{} was not created", name_of(path)),
                        What::Rename { from, .. } => format!("{} was not renamed", name_of(from)),
                    };
                    return self.refuse_entry(order, text);
                }
                (Some(Ok(Found::Unknown(reason))), _) => {
                    let text = match &order.what {
                        What::New(path) => {
                            format!("Unable to check whether {} was created", name_of(path))
                        }
                        What::Rename { from, .. } => {
                            format!("Unable to check whether {} was renamed", name_of(from))
                        }
                    };
                    return self.refuse_entry(order, format!("{text}: {reason}"));
                }
                (Some(Err(error)), _) => return self.refuse_entry(order, error.to_string()),
            },
        };
        Some(next)
    }

    /// Rename, if the lock for it is free and nothing speaks against it.
    fn begin_rename(&mut self, order: &Order, looks: u8, places: Places) -> Result<Stage, String> {
        let What::Rename { from, to } = &order.what else {
            return Err("Nothing to rename.".into());
        };
        let files = self.files_now(&order.server)?;
        let failed = |error: io::Error| error.to_string();
        let profile = self.shared.as_ref().map(|shared| shared.root().to_owned());
        let lock = ServerSaves::try_hold(profile.as_deref()).map_err(failed)?;
        let Some(lock) = lock else {
            return Ok(Stage::Waiting(looks, places));
        };
        match self.plan_rename(order, from, to, &places)? {
            Planned::Yes(plan) => {
                let (old, new) = (plan.from.clone(), plan.to.clone());
                let task = Task::start(move |cancel| {
                    Ok(rename(&files, &old, &new, &|| cancel.is_cancelled()))
                });
                Ok(Stage::Renaming(plan, lock, task.map_err(failed)?))
            }
            Planned::NotYet if looks < LOOKS => {
                let asked = self.paths_there(&order.server, from, &order.root)?;
                Ok(Stage::Looking(looks + 1, look_for(files, from, asked)?))
            }
            Planned::NotYet => Err(format!("Tabs in {} are opening. Try again.", name_of(from))),
        }
    }

    /// Whether every tab can follow the rename, with what is known of the
    /// server's folders. From here on nothing in the entry may be saved.
    fn plan_rename(
        &mut self,
        order: &Order,
        from: &Path,
        to: &Path,
        places: &Places,
    ) -> Result<Planned, String> {
        let server = &order.server;
        let paths = self.paths_there(server, from, &order.root)?;
        if !paths.is_subset(&places.asked) {
            return Ok(Planned::NotYet);
        }
        let leads_to = |path: &Path| places.leads_to.get(path);
        let name = from.file_name().unwrap_or_default();
        let real = reached(from, places).ok_or("The folder no longer exists.")?;
        let folder = real.parent().unwrap_or(&real);
        let root = leads_to(&order.root).map(PathBuf::as_path);
        if !is_as_told(folder, order.location.as_deref(), root) {
            return Err(MOVED.into());
        }
        // The same checks as for an entry of this computer. A link is renamed
        // itself, so that it matters to nothing that it leads to.
        if !places.is_link {
            if root.is_none_or(|root| root.starts_with(&real)) {
                return Err(ROOT_STAYS.into());
            }
            let mut above = from.ancestors().skip(1).filter_map(leads_to);
            if above.any(|above| above.starts_with(&real)) {
                return Err(leads_back(name));
            }
        }
        let leads_to = Resolved::There(server.clone(), places.leads_to.clone());
        let renamed = Renamed::on_server(from, places.is_link, leads_to);
        let affected = self.tabs_in(server, &renamed, to);
        self.check_tabs_rest(affected.iter().map(|&(id, _)| id), name)?;
        let destinations = self.save_destinations(Some(server));
        if destinations.iter().any(|path| renamed.reaches(path)) {
            return Err(wait_for_save(&shown(name)));
        }
        let mut spellings = match &self.shared {
            Some(shared) => {
                let (check, check_to) = (renamed.clone(), to.to_owned());
                let checked = shared.profile().call(move |registry| {
                    // The paths have to be those that an earlier rename left.
                    settle_first(registry)?;
                    registry.check_retarget(&check, &check_to)
                });
                let new = to.file_name().unwrap_or_default();
                checked.map_err(|error| not_followed(&error, name, new))?
            }
            None => vec![(from.to_owned(), to.to_owned())],
        };
        add_spellings(&mut spellings, &affected);
        Ok(Planned::Yes(Plan {
            renamed,
            spellings,
            to: folder.join(to.file_name().unwrap_or_default()),
            from: real,
        }))
    }

    /// The tabs of this window in the entry that gets the path `to`, each with
    /// what it has for the entry and what takes its place.
    fn tabs_in(
        &self,
        server: &Server,
        renamed: &Renamed,
        to: &Path,
    ) -> Vec<(TabId, (PathBuf, PathBuf))> {
        let tabs = self.tabs_there(server).into_iter();
        tabs.filter_map(|(id, path)| Some((id, renamed.spelling(&path, to)?)))
            .collect()
    }

    /// The server has renamed the entry, and the tabs follow. When they can not,
    /// it gets its old name back, which is the next stage. Only a rename that has
    /// just been done is taken back. After a reconnect it can be an old one, and
    /// others can have gone on with the new name.
    fn is_renamed(
        &mut self,
        order: &Order,
        plan: Plan,
        lock: Option<ServerSaves>,
    ) -> Option<Stage> {
        let What::Rename { from, to } = &order.what else {
            return None;
        };
        // A tab can have been opened since.
        let affected = self.tabs_in(&order.server, &plan.renamed, to);
        let mut spellings = plan.spellings;
        add_spellings(&mut spellings, &affected);
        match self.publish_rename(spellings, Some(order.server.clone())) {
            Ok(unconfirmed) => {
                drop(lock);
                self.follow_rename(affected, unconfirmed);
                let (from, server) = (name_of(from), &order.server.name);
                let told = format!("Renamed {from} to {} on {server}", name_of(to));
                self.answer_entry(order, Ok(to.clone()), told)
            }
            Err(error) => {
                let back = lock.filter(|_| !order.was_lost).and_then(|lock| {
                    let files = self.files_now(&order.server).ok()?;
                    let (new, old) = (plan.to, plan.from);
                    let task = Task::start(move |cancel| {
                        Ok(rename(&files, &new, &old, &|| cancel.is_cancelled()))
                    });
                    Some((lock, task.ok()?))
                });
                match back {
                    Some((lock, task)) => Some(Stage::GoingBack(error, lock, task)),
                    None => self.refuse_entry(order, left_behind(&error)),
                }
            }
        }
    }

    /// The server has made what was asked for. The panel opens a new file, unless
    /// the user has gone on to something else.
    fn is_made(&self, order: &Order) -> Option<Stage> {
        let What::New(path) = &order.what else {
            return None;
        };
        let told = format!("Created {} on {}", name_of(path), order.server.name);
        self.answer_entry(order, Ok(path.clone()), told)
    }

    /// Nothing has changed on the server, for this reason.
    fn refuse_entry(&self, order: &Order, reason: String) -> Option<Stage> {
        self.answer_entry(order, Err(reason.clone()), reason)
    }

    /// This is the end of it. The window knows whether anybody still waits for the
    /// answer, or whether the user has to be told what became of it.
    fn answer_entry(
        &self,
        order: &Order,
        result: Result<PathBuf, String>,
        told: String,
    ) -> Option<Stage> {
        self.event(Event::FolderEntryOnServer(ServerAnswer {
            id: order.id,
            result,
            told,
            was_lost: order.was_lost,
        }));
        None
    }

    /// The connection ended before the server said whether it has done it.
    fn lost_entry(&self, order: &Order) {
        let server = &order.server.name;
        let what = match &order.what {
            What::New(path) => format!("{} was created", name_of(path)),
            What::Rename { from, .. } => format!("{} was renamed", name_of(from)),
        };
        self.event(Event::FolderEntryLost(
            order.id,
            format!("Connection to {server} lost. ede checks later whether {what}."),
        ));
    }

    /// The server may be back, and can say whether the last request was done.
    /// Whatever keeps ede from asking now, it tries again: the user waits for the
    /// answer, and the tabs still have the old path.
    fn ask_again(&self, order: &Order, asked: Asked) -> Stage {
        let Ok(files) = self.files_now(&order.server) else {
            return Stage::Unclear(asked);
        };
        let lock = match &asked {
            Asked::New(_) => None,
            Asked::Rename(_) => {
                let profile = self.shared.as_ref().map(|shared| shared.root().to_owned());
                match ServerSaves::try_hold(profile.as_deref()) {
                    Ok(Some(lock)) => Some(lock),
                    _ => return Stage::Unclear(asked),
                }
            }
        };
        let question = asked.question();
        let task =
            Task::start(move |cancel| Ok(check(&files, &question, &|| cancel.is_cancelled())));
        match task {
            Ok(task) => Stage::Checking(asked, lock, task),
            Err(_) => Stage::Unclear(asked),
        }
    }
}

/// Have the server say where these paths lead to, and whether `from` is there.
pub(super) fn look_for(
    files: Files,
    from: &Path,
    asked: HashSet<PathBuf>,
) -> Result<Looking, String> {
    let from = from.to_owned();
    let task = Task::start(move |cancel| Ok(look(&files, &from, asked, &|| cancel.is_cancelled())));
    task.map_err(|error| error.to_string())
}

/// Where the entry `path` really is, which can be a link itself. Nothing when
/// its folder does not exist.
pub(super) fn reached(path: &Path, places: &Places) -> Option<PathBuf> {
    let folder = places.leads_to.get(path.parent()?)?;
    Some(folder.join(path.file_name()?))
}

/// What the tabs of this window have for the entry can be missing in the
/// catalog, when that has not heard of them yet.
fn add_spellings(spellings: &mut Spellings, affected: &[(TabId, (PathBuf, PathBuf))]) {
    for (_, spelling) in affected {
        if !spellings.contains(spelling) {
            spellings.push(spelling.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssh::files::tests::Remote;
    use std::fs;

    /// Only such names are asked about, as each of them takes requests.
    #[test]
    fn names_that_a_server_can_take_for_the_same() {
        for (one, other, expected) in [
            ("README.md", "readme.MD", true),
            ("\u{c9}t\u{e9}.txt", "\u{e9}t\u{e9}.txt", true),
            ("caf\u{e9}", "cafe\u{301}", true),
            ("CAFE\u{301}", "caf\u{e9}", true),
            ("\u{ac00}", "\u{1100}\u{1161}", true),
            ("caf\u{e9}", "cafe", false),
            ("a", "ab", false),
            ("a1.txt", "a2.txt", false),
            ("\u{5831}\u{544a}", "\u{5831}\u{5831}", false),
        ] {
            let is_one = can_be_same(OsStr::new(one), OsStr::new(other));
            assert_eq!(is_one, expected, "{one} {other}");
            assert_eq!(can_be_same(OsStr::new(other), OsStr::new(one)), expected);
        }
    }

    /// The user can have opened the folder by the name that is not listed.
    #[test]
    fn one_entry_has_two_names_and_is_listed_once() {
        let Some(remote) = Remote::new() else { return };
        let (one, other) = (remote.path("Site"), remote.path("site"));
        fs::write(&one, "one").unwrap();
        // This computer can take them for the same.
        let is_mac = other.exists();
        let files = remote.files();
        for (listed, unlisted) in [(&one, &other), (&other, &one)] {
            if !is_mac {
                let _ = fs::remove_file(&one);
                let _ = fs::remove_file(&other);
                fs::write(listed, "one").unwrap();
                fs::hard_link(listed, unlisted).unwrap();
                let gone = unlisted.clone();
                files.at_each_step(move |step| {
                    if step == Step::Listed {
                        fs::remove_file(&gone).unwrap();
                    }
                    Ok(())
                });
            }
            assert!(is_one_entry(&files, &one, &other, &|| false).unwrap());
        }
        files.at_each_step(|_| Ok(()));
        if !is_mac {
            // Two links to one file are two entries, and one file is not two.
            fs::hard_link(&other, &one).unwrap();
            assert!(!is_one_entry(&files, &one, &other, &|| false).unwrap());
            fs::remove_file(&one).unwrap();
            assert!(!is_one_entry(&files, &other, &one, &|| false).unwrap());
        }
    }

    /// The names above the entry count too, and each of them is asked about once.
    #[test]
    fn a_path_gets_the_names_that_the_folders_list() {
        let path = PathBuf::from;
        let mut leads_to = HashMap::new();
        for (asked, expected) in [
            ("/Srv/site/Docs/a", "/srv/Site/docs/a"),
            ("/srv/Site/docs", "/srv/Site/docs"),
            ("/srv/SITE", "/srv/Site"),
            ("/srv/SITE/other", "/srv/Site/other"),
            ("/", "/"),
            // An entry of its own.
            ("/srv/Site/DOCS/a", "/srv/Site/DOCS/a"),
        ] {
            leads_to.insert(path(expected), path(asked));
        }
        let mut asked = Vec::new();
        let is_one = &mut |one: &Path, other: &Path| {
            asked.push((one.to_owned(), other.to_owned()));
            Ok(other != Path::new("/srv/Site/DOCS"))
        };
        use_listed_names(Path::new("/srv/Site/docs"), &mut leads_to, is_one).unwrap();
        for (expected, now) in &leads_to {
            assert_eq!(now, expected);
        }
        asked.sort();
        let expected = [
            ("/srv", "/Srv"),
            ("/srv/Site", "/srv/SITE"),
            ("/srv/Site", "/srv/site"),
            ("/srv/Site/docs", "/srv/Site/DOCS"),
            ("/srv/Site/docs", "/srv/Site/Docs"),
        ];
        let expected = expected.map(|(one, other)| (path(one), path(other)));
        assert_eq!(asked, expected);
    }
}
