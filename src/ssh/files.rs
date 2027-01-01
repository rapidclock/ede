//! The files of a server, for the threads that want something of them.
//!
//! [`Files`] asks over a connection that is logged in and waits for the
//! answers, so its calls belong on a thread of their own. The thread of the
//! connection carries the requests (see [`super::connect`]); many of them can be
//! on the way at a time, also of several threads.
//!
//! Paths are bytes. ede changes nothing about them.

use super::{
    ask::random,
    command::Commands,
    connect::Shared,
    outcome,
    sftp::{
        AT_ONCE, Answer, Client, Handle, Job, NotUnderstood, Offers, Open, Refused, Reply, Request,
        WRITE, space,
    },
};
use std::{
    cell::Cell,
    collections::HashMap,
    fmt, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    time::{Duration, Instant},
};

pub(crate) use super::sftp::{Attributes, Name};

/// How often a waiting thread looks at whether to stop.
const TICK: Duration = Duration::from_millis(20);
/// How many requests for more names of a folder are on the way at a time.
const LISTS: usize = 8;
/// How many folders are listed at a time.
const FOLDERS: usize = 16;
/// How long ede waits for the removal of a file that it could not finish.
const REMOVAL: Duration = Duration::from_secs(5);
/// How many names a folder can list that nothing in it can have. Two are usual,
/// the folder itself and the one above it.
const NO_NAMES: usize = 1000;
/// The longest name that anything has. Linux allows 255 bytes, and a Mac 255
/// characters, which are up to 765 bytes.
const NAME_BYTES: usize = 1024;
/// The permissions of a new file: only the user can read it.
const PRIVATE: u32 = 0o600;
/// How much is shown of a server's own words.
const REASON: usize = 200;

/// The bits of [`Attributes::mode`] that say what kind of file it is.
const KIND: u32 = 0o170_000;
const FOLDER: u32 = 0o040_000;
const REGULAR: u32 = 0o100_000;
const LINK: u32 = 0o120_000;

impl Attributes {
    /// Whether it is a regular file. A server that does not say is not
    /// believed to have one.
    pub(crate) fn is_file(&self) -> bool {
        self.mode.is_some_and(|mode| mode & KIND == REGULAR)
    }

    pub(crate) fn is_folder(&self) -> bool {
        self.mode.is_some_and(|mode| mode & KIND == FOLDER)
    }

    pub(crate) fn is_link(&self) -> bool {
        self.mode.is_some_and(|mode| mode & KIND == LINK)
    }

    /// The permissions, with the special ones.
    #[cfg(test)]
    pub(crate) fn permissions(&self) -> Option<u32> {
        self.mode.map(|mode| mode & 0o7777)
    }
}

/// Why something with the files of a server was not done.
#[derive(Debug)]
pub(crate) enum Error {
    /// There is nothing of this name.
    NoSuchFile,
    /// The server does not permit it.
    Denied,
    /// Another reason of the server, which is safe to show.
    Refused(String),
    /// The connection is not there, or ended before the answer.
    Gone,
    /// Nobody wants it any more.
    Stopped,
    /// Something on this computer went wrong.
    Here(io::Error),
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Here(error)
    }
}

impl From<Refused> for Error {
    fn from(refused: Refused) -> Self {
        // The usual reasons are told in ede's words.
        match refused.code {
            Refused::NO_SUCH_FILE => return Self::NoSuchFile,
            Refused::DENIED => return Self::Denied,
            _ => {}
        }
        let text = String::from_utf8_lossy(&refused.text).replace('\n', " ");
        let text: String = outcome::clean(&text).chars().take(REASON).collect();
        Self::Refused(match (text.trim(), refused.code) {
            ("", Refused::UNSUPPORTED) => "The server cannot do that".into(),
            ("", Refused::END) => "The file ended".into(),
            ("", code) => format!("Failure ({code})"),
            (text, _) => text.into(),
        })
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchFile => formatter.write_str("No such file"),
            Self::Denied => formatter.write_str("Permission denied"),
            Self::Refused(text) => formatter.write_str(text),
            Self::Gone => formatter.write_str("the connection ended"),
            Self::Stopped => formatter.write_str("cancelled"),
            Self::Here(error) => error.fmt(formatter),
        }
    }
}

/// The steps of what ede does with files and folders, where a test can cut the
/// connection or let the step fail.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Step {
    /// Reading: where the path leads to, and what is there.
    Look,
    Read,
    /// A search reads the file at this place among those of one group. Some are
    /// read at the same time.
    Search(usize),
    /// Whether the file stayed the same meanwhile.
    LookAgain,
    /// Whether the file of the tab on screen has changed.
    Watch,
    /// Rename and Delete: whether another name is one of the same entry, and
    /// which of the two its folder lists.
    OtherName,
    Listed,
    /// Saving: whether a save that was cut off has put its text there.
    Arrived,
    /// Whether it is still the file that was opened.
    Same,
    /// Whether a new file can take its place without a loss.
    Faithful,
    Room,
    Create,
    /// Whether nobody else can read the new file.
    Private,
    Write,
    Permissions,
    Sync,
    /// Whether it is still the same file, just before the swap.
    SameAgain,
    /// The same, for its text. That can take long.
    Compare,
    Swap,
    Confirm,
    /// In a folder: something gets another name, or is made.
    Change,
    /// Whether a folder is still the one to delete something in.
    Check,
    /// Some entries are removed.
    Remove,
}

/// Files that ede made on a server and could not remove. They belong to a
/// destination and not to a connection: the next one removes them.
pub(super) type Unfinished = Arc<Mutex<Vec<PathBuf>>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|lock| lock.into_inner())
}

/// What the thread of a connection and those who want files of it share.
#[derive(Default)]
pub(super) struct Counter {
    /// The requests that the thread has not taken yet. `None` as long as the
    /// connection is not ready for them, and after its end.
    jobs: Mutex<Option<Vec<Job>>>,
    offers: OnceLock<Offers>,
    unfinished: Unfinished,
    /// The entries that are being removed, see [`Files::removing`].
    removing: Mutex<Vec<PathBuf>>,
    #[cfg(test)]
    pub(super) hook: Mutex<Option<Hook>>,
}

/// What a test does at each step. An error is the result of the step.
#[cfg(test)]
pub(crate) type Hook = Arc<dyn Fn(Step) -> Result<(), Error> + Send + Sync>;

impl Counter {
    pub(super) fn new(unfinished: Unfinished) -> Self {
        Self {
            unfinished,
            ..Self::default()
        }
    }

    /// Requests are taken from now on.
    pub(super) fn open(&self, offers: Offers) {
        let _ = self.offers.set(offers);
        *lock(&self.jobs) = Some(Vec::new());
    }

    /// The requests that came since the last look.
    pub(super) fn jobs(&self) -> Vec<Job> {
        lock(&self.jobs)
            .as_mut()
            .map_or_else(Vec::new, std::mem::take)
    }

    /// No request is taken any more. Who waits for one that was not carried
    /// out learns that the connection ended.
    pub(super) fn close(&self) {
        for job in lock(&self.jobs).take().into_iter().flatten() {
            let _ = job.to.send((job.tag, None));
        }
    }
}

/// What a connection does before everybody else: it asks how much the server
/// allows, and removes what an earlier connection left there.
pub(super) struct Setup {
    unfinished: Unfinished,
    to: Sender<(u64, Reply)>,
    from: Receiver<(u64, Reply)>,
    /// What each tag is about. `None` stands for the limits.
    asked: Vec<Option<PathBuf>>,
    /// How many answers are missing.
    open: usize,
}

impl Setup {
    pub(super) fn start(counter: &Counter, client: &mut Client) -> Self {
        let (to, from) = channel();
        let mut setup = Self {
            unfinished: counter.unfinished.clone(),
            to,
            from,
            asked: Vec::new(),
            open: 0,
        };
        if client.has_limits() {
            setup.ask(client, Request::Limits, None);
        }
        let left = lock(&setup.unfinished).clone();
        for path in left {
            setup.ask(client, Request::Lstat(bytes(&path)), Some(path));
        }
        setup
    }

    fn ask(&mut self, client: &mut Client, request: Request, path: Option<PathBuf>) {
        client.ask(Job {
            request,
            tag: self.asked.len() as u64,
            to: self.to.clone(),
        });
        self.asked.push(path);
        self.open += 1;
    }

    /// Take in the answers. True when nothing is left to do.
    pub(super) fn go_on(&mut self, client: &mut Client) -> Result<bool, NotUnderstood> {
        while let Ok((tag, reply)) = self.from.try_recv() {
            self.open -= 1;
            let path = self.asked[usize::try_from(tag).expect("a tag of ede")].take();
            match (path, reply) {
                (None, Some(Ok(Answer::Extended(limits)))) => client.allow(&limits)?,
                (Some(path), Some(Ok(Answer::Attributes(found)))) if found.is_file() => {
                    let remove = Request::Remove(bytes(&path));
                    self.ask(client, remove, Some(path));
                }
                // Removed, not there any more, or something else by now.
                (Some(path), Some(Ok(_))) => forget(&self.unfinished, &path),
                (Some(path), Some(Err(refused))) if refused.code == Refused::NO_SUCH_FILE => {
                    forget(&self.unfinished, &path);
                }
                _ => {}
            }
        }
        Ok(self.open == 0)
    }
}

fn forget(unfinished: &Unfinished, path: &Path) {
    lock(unfinished).retain(|other| other != path);
}

fn bytes(path: &Path) -> Vec<u8> {
    path.as_os_str().as_bytes().to_vec()
}

/// Says whether somebody still waits.
pub(crate) type Stop<'a> = &'a dyn Fn() -> bool;

/// The files of the server at the other end of a connection. Clones share the
/// connection.
#[derive(Clone)]
pub(crate) struct Files(pub(super) Arc<Shared>);

impl fmt::Debug for Files {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Files").finish_non_exhaustive()
    }
}

/// Says that an entry is being removed from the server, until it is dropped.
pub(crate) struct Removing {
    files: Files,
    /// Where the entry really is.
    real: PathBuf,
}

impl Drop for Removing {
    fn drop(&mut self) {
        let mut removing = lock(&self.files.0.files.removing);
        if let Some(at) = removing.iter().position(|real| *real == self.real) {
            removing.swap_remove(at);
        }
    }
}

/// A new file that ede made and that is not finished. It is removed when it is
/// dropped before [`Self::replace`] or [`Self::rename`] gave it its name; what
/// can not be removed then is removed at the next login.
pub(crate) struct New<'a> {
    files: &'a Files,
    path: PathBuf,
    handle: Option<Handle>,
    has_its_name: Cell<bool>,
}

impl Drop for New<'_> {
    fn drop(&mut self) {
        if self.has_its_name.get() {
            return;
        }
        let late = Instant::now() + REMOVAL;
        let stop = &|| Instant::now() >= late;
        // Some servers do not remove an open file.
        if let Some(handle) = self.handle.take() {
            let _ = self.files.done(handle.close(), stop);
        }
        match self.files.done(Request::Remove(bytes(&self.path)), stop) {
            Ok(()) | Err(Error::NoSuchFile) => {}
            Err(_) => lock(&self.files.0.files.unfinished).push(self.path.clone()),
        }
    }
}

/// A file that stays open while ede reads what is written to it.
pub(crate) struct Opened {
    files: Files,
    file: Handle,
    path: PathBuf,
    /// Where the path leads to.
    real: PathBuf,
}

/// Several requests on their way.
struct Batch<'a> {
    files: &'a Files,
    to: Sender<(u64, Reply)>,
    from: Receiver<(u64, Reply)>,
    open: usize,
}

impl Batch<'_> {
    fn send(&mut self, tag: u64, request: Request) -> Result<(), Error> {
        let job = Job {
            request,
            tag,
            to: self.to.clone(),
        };
        let shared = &self.files.0;
        let mut jobs = lock(&shared.files.jobs);
        let jobs = jobs.as_mut().ok_or(Error::Gone)?;
        // The thread is woken by the first of those that it takes together.
        if jobs.is_empty() {
            shared.wake();
        }
        jobs.push(job);
        self.open += 1;
        Ok(())
    }

    /// Wait for the next answer, whichever it is.
    fn next(&mut self, stop: Stop) -> Result<(u64, Result<Answer, Refused>), Error> {
        loop {
            if stop() {
                return Err(Error::Stopped);
            }
            match self.from.recv_timeout(TICK) {
                Ok((tag, reply)) => {
                    self.open -= 1;
                    return Ok((tag, reply.ok_or(Error::Gone)?));
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(Error::Gone),
            }
        }
    }
}

/// An answer that does not fit was already found by the client.
fn misfit() -> Error {
    Error::Refused("The server sent another answer".into())
}

/// The place that a tag of [`Files::ask_all`] stands for.
fn own_tag(tag: u64) -> usize {
    usize::try_from(tag).expect("a tag of ede")
}

/// The most bytes of a path that is kept. No system that a server runs on takes more.
const PATH_BYTES: usize = 4096;

/// The path in the answer to [`Request::RealPath`].
fn full_path(answer: Answer) -> Result<PathBuf, Error> {
    let Answer::Names(names) = answer else {
        return Err(misfit());
    };
    let path = names.into_iter().next().ok_or_else(misfit)?.name;
    let bytes = path.as_bytes();
    if bytes.first() != Some(&b'/') || bytes.contains(&0) || bytes.len() >= PATH_BYTES {
        return Err(Error::Refused("The server gave no full path".into()));
    }
    Ok(path.into())
}

/// A folder whose names are on their way.
struct Listing {
    /// The open folder, once the server has opened it.
    handle: Option<Handle>,
    /// How many requests of it have no answer yet, and how many may be so.
    open: usize,
    most: usize,
    /// Nothing more is asked of it. What was asked before can still bring names: a
    /// server may answer in another order.
    is_over: bool,
    /// Nobody wants more names of it.
    is_enough: bool,
    /// How many names there were that nothing in it can have.
    no_names: usize,
    error: Option<Error>,
}

impl Listing {
    /// One that was asked to be opened.
    fn new() -> Self {
        Self {
            handle: None,
            open: 1,
            // One answer holds about a hundred names. More than one is asked
            // for when the folder has more than that.
            most: 1,
            is_over: false,
            is_enough: false,
            no_names: 0,
            error: None,
        }
    }

    fn take(&mut self, answer: Result<Answer, Refused>, each: &mut dyn FnMut(Name) -> bool) {
        match answer {
            Ok(Answer::Handle(handle)) => self.handle = Some(handle),
            Ok(Answer::Names(names)) if !names.is_empty() => {
                for name in names {
                    if !is_name(name.name.as_bytes()) {
                        self.no_names += 1;
                    } else if !self.is_enough && !each(name) {
                        self.is_enough = true;
                        self.is_over = true;
                    }
                }
                if self.no_names > NO_NAMES {
                    self.fail(misfit());
                }
                self.most = LISTS;
            }
            Ok(_) => self.is_over = true,
            Err(refused) if self.handle.is_some() && refused.code == Refused::END => {
                self.is_over = true;
            }
            Err(refused) => self.fail(refused.into()),
        }
    }

    fn fail(&mut self, error: Error) {
        self.is_enough = true;
        self.is_over = true;
        self.error.get_or_insert(error);
    }
}

/// Where a path leads to, and what there is at another one.
type Both = (Result<PathBuf, Error>, Result<Attributes, Error>);

impl Files {
    /// The name of the server, as the user knows it.
    pub(crate) fn server(&self) -> &str {
        &self.0.name
    }

    /// The means to run commands on the same server.
    pub(crate) fn commands(&self) -> Commands {
        Commands(self.0.clone())
    }

    /// Whether these are the files of the same connection.
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Whether the connection has ended. Nothing that is asked gets an answer
    /// any more.
    pub(crate) fn are_gone(&self) -> bool {
        lock(&self.0.files.jobs).is_none()
    }

    /// Have everybody with these files know that the entry `real` is being
    /// removed with all that is in it.
    pub(crate) fn removing(&self, real: PathBuf) -> Removing {
        lock(&self.0.files.removing).push(real.clone());
        let files = self.clone();
        Removing { files, real }
    }

    /// Whether the file or folder `real` goes with something that is being
    /// removed. Whoever only knows a path has to have it resolved first: only
    /// the server knows about the links in it.
    pub(crate) fn is_being_removed(&self, real: &Path) -> bool {
        let removing = lock(&self.0.files.removing);
        removing.iter().any(|entry| real.starts_with(entry))
    }

    /// Whether the connection has ended because the server left a request
    /// without an answer, and not because the network was gone.
    pub(crate) fn fell_silent(&self) -> bool {
        self.0.is_silent()
    }

    /// End the connection because its server does not answer any more.
    pub(crate) fn give_up(&self) {
        self.0.set_silent();
    }

    /// Do this at each step from now on.
    #[cfg(test)]
    pub(crate) fn at_each_step(
        &self,
        hook: impl Fn(Step) -> Result<(), Error> + Send + Sync + 'static,
    ) {
        *lock(&self.0.files.hook) = Some(Arc::new(hook));
    }

    /// End the connection, as when the network is gone.
    #[cfg(test)]
    pub(crate) fn cut(&self) {
        self.0.lose();
        // Nothing that is asked from now on reaches the server.
        while lock(&self.0.files.jobs).is_some() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn batch(&self) -> Batch<'_> {
        let (to, from) = channel();
        Batch {
            files: self,
            to,
            from,
            open: 0,
        }
    }

    /// Ask for one thing and wait for the answer.
    fn ask(&self, request: Request, stop: Stop) -> Result<Answer, Error> {
        let mut batch = self.batch();
        batch.send(0, request)?;
        Ok(batch.next(stop)?.1?)
    }

    fn done(&self, request: Request, stop: Stop) -> Result<(), Error> {
        self.ask(request, stop).map(drop)
    }

    fn attributes(&self, request: Request, stop: Stop) -> Result<Attributes, Error> {
        match self.ask(request, stop)? {
            Answer::Attributes(attributes) => Ok(attributes),
            _ => Err(misfit()),
        }
    }

    fn handle(&self, request: Request, stop: Stop) -> Result<Handle, Error> {
        match self.ask(request, stop)? {
            Answer::Handle(handle) => Ok(handle),
            _ => Err(misfit()),
        }
    }

    fn offers(&self) -> Result<Offers, Error> {
        self.0.files.offers.get().copied().ok_or(Error::Gone)
    }

    /// A step of reading or saving begins.
    #[allow(clippy::unused_self, clippy::unnecessary_wraps)] // Outside of tests.
    pub(crate) fn step(&self, step: Step) -> Result<(), Error> {
        #[cfg(test)]
        {
            let hook = lock(&self.0.files.hook).clone();
            if let Some(hook) = hook {
                return hook(step);
            }
        }
        let _ = step;
        Ok(())
    }

    /// The full path that `path` leads to.
    pub(crate) fn resolve(&self, path: &Path, stop: Stop) -> Result<PathBuf, Error> {
        full_path(self.ask(Request::RealPath(bytes(path)), stop)?)
    }

    /// The folder that a login starts in, the home folder of the user.
    pub(crate) fn home(&self, stop: Stop) -> Result<PathBuf, Error> {
        self.resolve(Path::new("."), stop)
    }

    /// What there is at `path`, a link when it is one.
    pub(crate) fn look(&self, path: &Path, stop: Stop) -> Result<Attributes, Error> {
        self.attributes(Request::Lstat(bytes(path)), stop)
    }

    /// What there is where `path` leads to.
    pub(crate) fn look_through(&self, path: &Path, stop: Stop) -> Result<Attributes, Error> {
        self.attributes(Request::Stat(bytes(path)), stop)
    }

    /// Ask `count` things at once, as many as the server may have before it.
    /// `take` gets each answer with its number, in no certain order.
    fn ask_all(
        &self,
        count: usize,
        request: &dyn Fn(usize) -> Request,
        take: &mut dyn FnMut(usize, Result<Answer, Refused>) -> Result<(), Error>,
        stop: Stop,
    ) -> Result<(), Error> {
        let mut batch = self.batch();
        let mut next = 0;
        loop {
            while batch.open < AT_ONCE && next < count {
                batch.send(next as u64, request(next))?;
                next += 1;
            }
            if batch.open == 0 {
                return Ok(());
            }
            let (tag, answer) = batch.next(stop)?;
            take(own_tag(tag), answer)?;
        }
    }

    fn attributes_of_all(
        &self,
        paths: &[PathBuf],
        request: fn(Vec<u8>) -> Request,
        found: &mut dyn FnMut(usize, Result<Attributes, Error>),
        stop: Stop,
    ) -> Result<(), Error> {
        let mut take = |at, answer| {
            found(
                at,
                match answer {
                    Ok(Answer::Attributes(attributes)) => Ok(attributes),
                    Ok(_) => return Err(misfit()),
                    Err(refused) => Err(Error::from(refused)),
                },
            );
            Ok(())
        };
        let request = |at: usize| request(bytes(&paths[at]));
        self.ask_all(paths.len(), &request, &mut take, stop)
    }

    /// [`Self::look`] for many paths at once. `found` gets each result with the
    /// place of its path, in no certain order.
    pub(crate) fn look_all(
        &self,
        paths: &[PathBuf],
        found: &mut dyn FnMut(usize, Result<Attributes, Error>),
        stop: Stop,
    ) -> Result<(), Error> {
        self.attributes_of_all(paths, Request::Lstat, found, stop)
    }

    /// The same for [`Self::look_through`].
    pub(crate) fn look_through_all(
        &self,
        paths: &[PathBuf],
        found: &mut dyn FnMut(usize, Result<Attributes, Error>),
        stop: Stop,
    ) -> Result<(), Error> {
        self.attributes_of_all(paths, Request::Stat, found, stop)
    }

    /// The same for [`Self::resolve`].
    pub(crate) fn resolve_all(
        &self,
        paths: &[PathBuf],
        found: &mut dyn FnMut(usize, Result<PathBuf, Error>),
        stop: Stop,
    ) -> Result<(), Error> {
        let mut take = |at, answer| {
            found(
                at,
                match answer {
                    Ok(answer) => full_path(answer),
                    Err(refused) => Err(Error::from(refused)),
                },
            );
            Ok(())
        };
        let request = |at: usize| Request::RealPath(bytes(&paths[at]));
        self.ask_all(paths.len(), &request, &mut take, stop)
    }

    /// [`Self::resolve`] for `path` and [`Self::look`] for `other`, asked at once.
    pub(crate) fn resolve_and_look(
        &self,
        path: &Path,
        other: &Path,
        stop: Stop,
    ) -> Result<Both, Error> {
        let (mut real, mut there) = (None, None);
        let request = |at| match at {
            0 => Request::RealPath(bytes(path)),
            _ => Request::Lstat(bytes(other)),
        };
        let mut take = |at, answer: Result<Answer, Refused>| {
            let answer = answer.map_err(Error::from);
            match (at, answer) {
                (0, answer) => real = Some(answer.and_then(full_path)),
                (_, Ok(Answer::Attributes(found))) => there = Some(Ok(found)),
                (_, Ok(_)) => return Err(misfit()),
                (_, Err(error)) => there = Some(Err(error)),
            }
            Ok(())
        };
        self.ask_all(2, &request, &mut take, stop)?;
        real.zip(there).ok_or_else(misfit)
    }

    /// The full path that each path leads to, and what there is at the path
    /// itself, a link when it is one. `found` gets each result with the place of
    /// its path, in no certain order.
    pub(crate) fn place_all(
        &self,
        paths: &[PathBuf],
        found: &mut dyn FnMut(usize, Result<(PathBuf, Attributes), Error>),
        stop: Stop,
    ) -> Result<(), Error> {
        // The first answer about each, until the second one is there.
        let mut halves: HashMap<usize, Result<Answer, Refused>> = HashMap::new();
        let request = |at: usize| {
            let path = bytes(&paths[at / 2]);
            if at.is_multiple_of(2) {
                Request::Lstat(path)
            } else {
                Request::RealPath(path)
            }
        };
        let mut take = |at: usize, answer| {
            let at = at / 2;
            let Some(other) = halves.remove(&at) else {
                halves.insert(at, answer);
                return Ok(());
            };
            let both = other.and_then(|other| Ok((other, answer?)));
            found(
                at,
                match both {
                    Err(refused) => Err(refused.into()),
                    Ok(
                        (Answer::Attributes(attributes), real)
                        | (real, Answer::Attributes(attributes)),
                    ) => full_path(real).map(|real| (real, attributes)),
                    Ok(_) => return Err(misfit()),
                },
            );
            Ok(())
        };
        self.ask_all(2 * paths.len(), &request, &mut take, stop)
    }

    /// Give each name in a folder to `each`, until that is false. Names that
    /// nothing in the folder can have are left out.
    pub(crate) fn list(
        &self,
        path: &Path,
        each: &mut dyn FnMut(Name) -> bool,
        stop: Stop,
    ) -> Result<(), Error> {
        let mut result = Ok(());
        self.list_all(
            &[path.to_owned()],
            &mut |_, name| each(name),
            &mut |_, listed| result = listed,
            stop,
        )?;
        result
    }

    /// [`Self::list`] for many folders, some of them at a time. `each` gets
    /// every name with the place of its folder. It is false when it wants no
    /// more of that folder. `done` gets how the listing of each folder ended.
    pub(crate) fn list_all(
        &self,
        folders: &[PathBuf],
        each: &mut dyn FnMut(usize, Name) -> bool,
        done: &mut dyn FnMut(usize, Result<(), Error>),
        stop: Stop,
    ) -> Result<(), Error> {
        let mut batch = self.batch();
        let mut listings: HashMap<usize, Listing> = HashMap::new();
        let mut next = 0;
        loop {
            while listings.len() < FOLDERS && next < folders.len() {
                batch.send(next as u64, Request::OpenDir(bytes(&folders[next])))?;
                listings.insert(next, Listing::new());
                next += 1;
            }
            if batch.open == 0 {
                return Ok(());
            }
            let (tag, answer) = batch.next(stop)?;
            let at = own_tag(tag);
            let listing = listings.get_mut(&at).ok_or_else(misfit)?;
            listing.open -= 1;
            listing.take(answer, &mut |name| each(at, name));
            while let Some(handle) = &listing.handle
                && !listing.is_over
                && listing.open < listing.most
            {
                batch.send(tag, Request::ReadDir(handle.bytes()))?;
                listing.open += 1;
            }
            if listing.open == 0 {
                let error = listings.remove(&at).and_then(|listing| listing.error);
                done(at, error.map_or(Ok(()), Err));
            }
        }
    }

    /// Make an empty file, which the server gives what its mask leaves of the
    /// permissions `mode`. It fails when there is something of that name.
    pub(crate) fn make_file(&self, path: &Path, mode: u32, stop: Stop) -> Result<(), Error> {
        self.step(Step::Change)?;
        self.handle(Request::Open(bytes(path), Open::New(mode)), stop)
            .map(drop)
    }

    /// The same for an empty folder.
    pub(crate) fn make_folder(&self, path: &Path, mode: u32, stop: Stop) -> Result<(), Error> {
        self.step(Step::Change)?;
        self.done(Request::MakeFolder(bytes(path), mode), stop)
    }

    /// Give something another name. It fails when that is there.
    pub(crate) fn rename(&self, from: &Path, to: &Path, stop: Stop) -> Result<(), Error> {
        self.step(Step::Change)?;
        self.done(Request::Rename(bytes(from), bytes(to)), stop)
    }

    /// The same, but it takes the place of what is there. For a name that is
    /// only spelled in another way, which the server takes for the same.
    pub(crate) fn respell(&self, from: &Path, to: &Path, stop: Stop) -> Result<(), Error> {
        self.step(Step::Change)?;
        self.done(Request::Replace(bytes(from), bytes(to)), stop)
    }

    /// Remove files and links, or empty folders, all at once. `removed` gets the
    /// end of each with the place of its path.
    pub(crate) fn remove_all(
        &self,
        paths: &[PathBuf],
        are_folders: bool,
        removed: &mut dyn FnMut(usize, Result<(), Error>),
        stop: Stop,
    ) -> Result<(), Error> {
        let mut take = |at, answer: Result<Answer, Refused>| {
            removed(at, answer.map(drop).map_err(Error::from));
            Ok(())
        };
        let request = |at: usize| {
            let path = bytes(&paths[at]);
            if are_folders {
                Request::RemoveFolder(path)
            } else {
                Request::Remove(path)
            }
        };
        self.ask_all(paths.len(), &request, &mut take, stop)
    }

    /// Read the first `size` bytes of a file. `take` gets them in pieces, with
    /// the place of each, in no certain order. False when the file has fewer
    /// or more bytes than that.
    pub(crate) fn read(
        &self,
        path: &Path,
        size: u64,
        take: &mut dyn FnMut(u64, &[u8]) -> io::Result<()>,
        stop: Stop,
    ) -> Result<bool, Error> {
        let file = self.handle(Request::Open(bytes(path), Open::Read), stop)?;
        let most = self.offers()?.read;
        let mut batch = self.batch();
        // What was asked for at each place, and the rests of short answers.
        let mut asked = HashMap::new();
        let mut rests: Vec<(u64, u32)> = Vec::new();
        let mut next = 0;
        let mut is_end_asked = false;
        loop {
            while batch.open < AT_ONCE {
                let (place, length) = if let Some(rest) = rests.pop() {
                    rest
                } else if next < size {
                    let length = u32::try_from(size - next).unwrap_or(most).min(most);
                    let place = next;
                    next += u64::from(length);
                    (place, length)
                } else if !is_end_asked {
                    is_end_asked = true;
                    (size, 1)
                } else {
                    break;
                };
                asked.insert(place, length);
                batch.send(place, Request::Read(file.bytes(), place, length))?;
            }
            if batch.open == 0 {
                return Ok(true);
            }
            let (place, answer) = batch.next(stop)?;
            let length = asked.remove(&place).ok_or_else(misfit)?;
            match answer {
                Ok(Answer::Data(_)) if place >= size => return Ok(false),
                Ok(Answer::Data(data)) => {
                    take(place, &data)?;
                    // No longer than what was asked for.
                    let got = u32::try_from(data.len()).unwrap_or(length);
                    if got < length {
                        rests.push((place + u64::from(got), length - got));
                    }
                }
                Ok(_) => return Err(misfit()),
                Err(refused) if refused.code == Refused::END => {
                    if place < size {
                        return Ok(false);
                    }
                }
                Err(refused) => return Err(refused.into()),
            }
        }
    }

    /// Open the regular file that `path` leads to, for whoever reads it while it
    /// grows.
    pub(crate) fn open(&self, path: &Path, stop: Stop) -> Result<Opened, Error> {
        self.step(Step::Look)?;
        // The server would wait for the other end of a pipe, and answer nobody
        // meanwhile.
        if !self.look_through(path, stop)?.is_file() {
            return Err(Error::Refused("Not a regular file".into()));
        }
        let real = self.resolve(path, stop)?;
        Ok(Opened {
            file: self.handle(Request::Open(bytes(path), Open::Read), stop)?,
            files: self.clone(),
            path: path.to_owned(),
            real,
        })
    }

    /// How many bytes there is room for where `path` is. `None` when the server
    /// does not say.
    pub(crate) fn space(&self, path: &Path, stop: Stop) -> Result<Option<u64>, Error> {
        if !self.offers()?.space {
            return Ok(None);
        }
        match self.ask(Request::Space(bytes(path)), stop) {
            Ok(Answer::Extended(answer)) => Ok(space(&answer)),
            Err(error @ (Error::Gone | Error::Stopped)) => Err(error),
            _ => Ok(None),
        }
    }

    /// Whether a file can take the place of another in one step.
    pub(crate) fn can_replace(&self) -> Result<bool, Error> {
        Ok(self.offers()?.replace)
    }

    /// Make a new file that only the user can read. It fails when there is
    /// something of that name. Some servers and file systems have their own
    /// mind about permissions: when others can read the file nevertheless, more
    /// of them than `may` allows, it fails too.
    pub(crate) fn create(&self, path: PathBuf, may: u32, stop: Stop) -> Result<New<'_>, Error> {
        let request = Request::Open(bytes(&path), Open::New(PRIVATE));
        let handle = match self.handle(request, stop) {
            // It is not there, or it is not ede's.
            Err(error) if !matches!(error, Error::Gone | Error::Stopped) => return Err(error),
            handle => handle,
        };
        let mut new = New {
            files: self,
            path,
            handle: None,
            has_its_name: Cell::new(false),
        };
        // Without an answer it can be there, and goes with `new`.
        new.handle = Some(handle?);
        self.step(Step::Private)?;
        let others = || Ok::<_, Error>(new.look(stop)?.mode.unwrap_or(0o777) & 0o077);
        if others()? != 0 {
            let private = Attributes {
                mode: Some(PRIVATE),
                ..Attributes::default()
            };
            // What else came of it is looked at.
            if let Err(error @ (Error::Gone | Error::Stopped)) = new.change(private, stop) {
                return Err(error);
            }
            if others()? & !may != 0 {
                let reason = "unable to keep the new file private";
                return Err(Error::Refused(reason.into()));
            }
        }
        Ok(new)
    }
}

impl Opened {
    /// Where the path led to when the file was opened.
    pub(crate) fn real(&self) -> &Path {
        &self.real
    }

    /// What the server says of the open file.
    pub(crate) fn attributes(&self, stop: Stop) -> Result<Attributes, Error> {
        self.files
            .attributes(Request::Fstat(self.file.bytes()), stop)
    }

    /// What the server says of the open file, and then of what its path leads to
    /// now. The two are of slightly different moments.
    pub(crate) fn look(
        &self,
        stop: Stop,
    ) -> Result<(Attributes, Result<Attributes, Error>), Error> {
        let mut batch = self.files.batch();
        batch.send(0, Request::Fstat(self.file.bytes()))?;
        self.files.step(Step::LookAgain)?;
        batch.send(1, Request::Stat(bytes(&self.path)))?;
        let mut answers = [None, None];
        while batch.open > 0 {
            let (tag, answer) = batch.next(stop)?;
            answers[own_tag(tag)] = Some(match answer {
                Ok(Answer::Attributes(attributes)) => Ok(attributes),
                Ok(_) => return Err(misfit()),
                Err(refused) => Err(Error::from(refused)),
            });
        }
        let [Some(open), Some(path)] = answers else {
            return Err(misfit());
        };
        Ok((open?, path))
    }

    /// Read at most `length` bytes from `place` on, and then once more the
    /// `before` bytes in front of them. Each comes out shorter where the file
    /// ends, and the first one also where the server gives less at once.
    pub(crate) fn read(
        &self,
        place: u64,
        length: usize,
        before: usize,
        stop: Stop,
    ) -> Result<(Vec<u8>, Vec<u8>), Error> {
        self.files.step(Step::Read)?;
        let most = self.files.offers()?.read as usize;
        let mut pieces: Vec<_> = (0..length)
            .step_by(most.max(1))
            .take(AT_ONCE - 1)
            .map(|at| (place + at as u64, most.min(length - at)))
            .collect();
        // The server reads them in this order.
        if before > 0 {
            pieces.push((place.saturating_sub(before as u64), before));
        }
        let mut batch = self.files.batch();
        for (tag, (place, length)) in pieces.iter().enumerate() {
            let length = u32::try_from(*length).unwrap_or(u32::MAX);
            batch.send(tag as u64, Request::Read(self.file.bytes(), *place, length))?;
        }
        let mut answers = vec![Vec::new(); pieces.len()];
        while batch.open > 0 {
            let (tag, answer) = batch.next(stop)?;
            answers[own_tag(tag)] = match answer {
                Ok(Answer::Data(data)) => data,
                Ok(_) => return Err(misfit()),
                Err(refused) if refused.code == Refused::END => Vec::new(),
                Err(refused) => return Err(refused.into()),
            };
        }
        let witness = if before > 0 {
            answers.pop().unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut data = Vec::with_capacity(length);
        for (answer, (_, length)) in answers.iter().zip(&pieces) {
            data.extend_from_slice(answer);
            // What comes after a gap is read the next time.
            if answer.len() < *length {
                break;
            }
        }
        Ok((data, witness))
    }
}

impl New<'_> {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    fn handle(&self) -> Result<Vec<u8>, Error> {
        self.handle.as_ref().map(Handle::bytes).ok_or(Error::Gone)
    }

    /// Write `size` bytes. `give` fills each piece, in order.
    pub(crate) fn write(
        &self,
        size: u64,
        give: &mut dyn FnMut(u64, &mut [u8]) -> io::Result<()>,
        stop: Stop,
    ) -> Result<(), Error> {
        let handle = self.handle()?;
        let mut batch = self.files.batch();
        let mut next = 0;
        loop {
            while batch.open < AT_ONCE && next < size {
                let length = (size - next).min(WRITE as u64);
                let mut piece = vec![0; usize::try_from(length).expect("a short piece")];
                give(next, &mut piece)?;
                batch.send(next, Request::Write(handle.clone(), next, piece))?;
                next += length;
            }
            if batch.open == 0 {
                return Ok(());
            }
            batch.next(stop)?.1?;
        }
    }

    pub(crate) fn look(&self, stop: Stop) -> Result<Attributes, Error> {
        self.files.attributes(Request::Fstat(self.handle()?), stop)
    }

    /// Give it these permissions, or this owner and group.
    pub(crate) fn change(&self, attributes: Attributes, stop: Stop) -> Result<(), Error> {
        self.files
            .done(Request::Fsetstat(self.handle()?, attributes), stop)
    }

    /// Have the server write it to its disk, when it can, and close it.
    pub(crate) fn finish(&mut self, stop: Stop) -> Result<(), Error> {
        if self.files.offers()?.sync {
            self.files.done(Request::Sync(self.handle()?), stop)?;
        }
        let handle = self.handle.take().ok_or(Error::Gone)?;
        self.files.done(handle.close(), stop)
    }

    /// Let it take the place of the file `path`, in one step.
    pub(crate) fn replace(&self, path: &Path, stop: Stop) -> Result<(), Error> {
        self.named(Request::Replace(bytes(&self.path), bytes(path)), stop)
    }

    /// Give it the name `path`, which must not be there.
    pub(crate) fn rename(&self, path: &Path, stop: Stop) -> Result<(), Error> {
        self.named(Request::Rename(bytes(&self.path), bytes(path)), stop)
    }

    fn named(&self, request: Request, stop: Stop) -> Result<(), Error> {
        self.files.done(request, stop)?;
        self.has_its_name.set(true);
        Ok(())
    }
}

/// Whether something in a folder can have this name.
fn is_name(text: &[u8]) -> bool {
    !matches!(text, b"" | b"." | b"..")
        && text.len() <= NAME_BYTES
        && !text.iter().any(|byte| matches!(byte, 0 | b'/'))
}

/// A name for a file that is not finished. Nobody else has one like it.
pub(crate) fn new_name() -> io::Result<String> {
    Ok(format!(".ede-save-{}", &random()?[..8]))
}

#[cfg(test)]
pub(crate) mod tests {
    //! Files of a real server, which is this computer, and answers that only a
    //! broken server gives.

    use super::super::{
        Ssh,
        command::tests::sftp_server,
        connect::{
            Connection, Event,
            tests::{logged_in, login, next, stand_in, target},
        },
        outcome::Outcome,
        test_server::{Server, config, make_program},
        tests::Fixture,
    };
    use super::*;
    use crate::test_support::deadline;
    use std::{
        ffi::OsStr,
        fs,
        io::Write,
        os::unix::ffi::OsStringExt,
        os::unix::fs::{MetadataExt, PermissionsExt, symlink},
        thread,
    };

    const ON: Stop = &|| false;

    /// A server with a folder of its own, and a connection to it.
    pub(crate) struct Remote {
        pub fixture: Fixture,
        pub ssh: Ssh,
        pub server: Server,
        pub connection: Connection,
        folder: PathBuf,
    }

    impl Remote {
        pub(crate) fn new() -> Option<Self> {
            Self::with(|_| "Subsystem sftp internal-sftp\n".into())
        }

        /// With the options that the test makes for the server.
        pub(crate) fn with(options: impl FnOnce(&mut Fixture) -> String) -> Option<Self> {
            let mut fixture = Fixture::real()?;
            let server = Server::start(&options(&mut fixture))?;
            let ssh = fixture.ssh();
            // The path of a Mac's own folder for this is longer than the fields
            // that show it.
            let folder = fixture.root().join("files");
            fs::create_dir(&folder).unwrap();
            // What is made on a Mac gets the group of its folder. That of `/tmp`
            // is not one of the user's, who then can not set the bit for it.
            nix::unistd::chown(&folder, None, Some(nix::unistd::Gid::effective())).unwrap();
            let connection = connect(&fixture, &ssh, &server);
            Some(Self {
                folder: folder.canonicalize().unwrap(),
                fixture,
                ssh,
                server,
                connection,
            })
        }

        /// A server on which the user's home is the folder of this test. The
        /// script `first` runs before the program that serves files, which gets
        /// what `set` leaves as its arguments.
        pub(crate) fn with_home(first: &str) -> Option<Self> {
            let mut folder = PathBuf::new();
            let mut remote = Self::with(|fixture| {
                folder = fixture.root().join("rt");
                fs::create_dir(&folder).unwrap();
                folder = folder.canonicalize().unwrap();
                let force = fixture.program(
                    "force",
                    &format!(
                        "#!/bin/sh\ncd '{}'\ncase $SSH_ORIGINAL_COMMAND in *sftp*) {first}\n\
                         exec {} \"$@\";; esac\nexec $SSH_ORIGINAL_COMMAND\n",
                        folder.display(),
                        sftp_server(),
                    ),
                );
                format!(
                    "Subsystem sftp internal-sftp\nForceCommand exec {}\n",
                    force.display()
                )
            })?;
            remote.folder = folder;
            Some(remote)
        }

        /// A server that runs this script in the place of `ls`.
        pub(crate) fn with_ls(script: &str) -> Option<Self> {
            let remote = Self::with_programs()?;
            remote.program("ls", script);
            Some(remote)
        }

        /// A server that looks for the programs of a command in a folder of the
        /// test first, see [`Self::program`].
        pub(crate) fn with_programs() -> Option<Self> {
            Self::with(|fixture| {
                let programs = fixture.root().join("programs");
                fs::create_dir(&programs).unwrap();
                let force = fixture.program(
                    "force",
                    &format!(
                        "#!/bin/sh\ncase $SSH_ORIGINAL_COMMAND in *sftp*) exec {};; esac\n\
                         PATH='{}':$PATH exec $SSH_ORIGINAL_COMMAND\n",
                        sftp_server(),
                        programs.display(),
                    ),
                );
                format!(
                    "Subsystem sftp internal-sftp\nForceCommand exec {}\n",
                    force.display()
                )
            })
        }

        /// Have the server run this script in the place of a program.
        pub(crate) fn program(&self, name: &str, script: &str) {
            let path = self.fixture.root().join("programs").join(name);
            make_program(&path, &format!("#!/bin/sh\n{script}\n"));
        }

        pub(crate) fn files(&self) -> Files {
            self.connection.files()
        }

        /// Log in once more.
        pub(crate) fn connect_again(&mut self) {
            self.connection = connect(&self.fixture, &self.ssh, &self.server);
        }

        pub(crate) fn path(&self, name: impl AsRef<OsStr>) -> PathBuf {
            self.folder.join(name.as_ref())
        }

        /// The folder of this test on the server.
        pub(crate) fn home(&self) -> String {
            self.folder.display().to_string()
        }

        pub(crate) fn write(&self, name: impl AsRef<OsStr>, text: &[u8]) -> PathBuf {
            let path = self.path(name);
            fs::write(&path, text).unwrap();
            path
        }

        /// What is in the folder.
        pub(crate) fn names(&self) -> Vec<String> {
            let names = fs::read_dir(&self.folder).unwrap();
            let names = names.map(|name| name.unwrap().file_name().to_string_lossy().into_owned());
            let mut names: Vec<_> = names.collect();
            names.sort();
            names
        }
    }

    fn connect(fixture: &Fixture, ssh: &Ssh, server: &Server) -> Connection {
        let known = fixture.home.join("known");
        server.make_known(&known, &server.host());
        let settings = config([server.target("web1", &known)]);
        let connection = ssh.connect(login("web1", settings)).unwrap();
        assert!(!logged_in(&connection));
        connection
    }

    fn read_all(files: &Files, path: &Path, size: u64) -> Result<Option<Vec<u8>>, Error> {
        let mut all = vec![0; usize::try_from(size).unwrap()];
        let mut take = |place: u64, piece: &[u8]| {
            let place = usize::try_from(place).unwrap();
            all[place..place + piece.len()].copy_from_slice(piece);
            Ok(())
        };
        let is_all = files.read(path, size, &mut take, ON)?;
        Ok(is_all.then_some(all))
    }

    /// Bytes of which no two places of one page look alike.
    pub(crate) fn text(size: usize) -> Vec<u8> {
        (0..size).map(|at| (at / 251 + at) as u8).collect()
    }

    fn write_all(new: &New, text: &[u8]) -> Result<(), Error> {
        let mut give = |place: u64, piece: &mut [u8]| {
            let place = usize::try_from(place).unwrap();
            piece.copy_from_slice(&text[place..place + piece.len()]);
            Ok(())
        };
        new.write(text.len() as u64, &mut give, ON)
    }

    #[test]
    fn files_of_every_size_arrive_whole() {
        let Some(remote) = Remote::new() else {
            return;
        };
        let files = remote.files();
        for size in [0, 1, 65_535, 65_536, 65_537, 20_000_000] {
            let text = text(size);
            let path = remote.write("from", &text);
            let found = files.look(&path, ON).unwrap();
            assert!(found.is_file() && !found.is_folder() && !found.is_link());
            assert_eq!(found.size, Some(size as u64));
            let read = read_all(&files, &path, size as u64).unwrap();
            assert!(read.unwrap() == text, "{size}");

            let mut new = files.create(remote.path("new"), 0, ON).unwrap();
            write_all(&new, &text).unwrap();
            assert_eq!(new.look(ON).unwrap().size, Some(size as u64));
            new.finish(ON).unwrap();
            new.replace(&path, ON).unwrap();
            drop(new);
            assert!(fs::read(&path).unwrap() == text, "{size}");
            assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o600);
            assert_eq!(remote.names(), ["from"]);
        }
        // The size that was asked for is not the size that is there.
        let path = remote.write("other", &text(100_000));
        for size in [0, 99_999, 100_001, 200_000] {
            assert!(read_all(&files, &path, size).unwrap().is_none(), "{size}");
        }
    }

    /// C11: a file is read as it grows, and what is in front of the new text comes
    /// once more. A file that was replaced or cut short is noticed.
    #[test]
    fn an_open_file_is_read_as_it_grows() {
        let Some(remote) = Remote::new() else { return };
        let files = remote.files();
        let first = text(300_000);
        let path = remote.write("app.log", &first);
        symlink(&path, remote.path("link.log")).unwrap();
        let open = files.open(&remote.path("link.log"), ON).unwrap();
        assert_eq!(open.real(), path);
        // More than one request can hold.
        assert_eq!(
            open.read(0, 1 << 20, 0, ON).unwrap(),
            (first.clone(), Vec::new())
        );
        assert_eq!(
            open.read(200_000, 50_000, 4096, ON).unwrap(),
            (
                first[200_000..250_000].to_vec(),
                first[195_904..200_000].to_vec()
            )
        );
        let mut file = fs::File::options().append(true).open(&path).unwrap();
        file.write_all(b"more").unwrap();
        let (now, there) = open.look(ON).unwrap();
        assert_eq!(now.size, Some(300_004));
        assert_eq!(there.unwrap(), now);
        assert_eq!(
            open.read(300_000, 4, 2, ON).unwrap(),
            (b"more".to_vec(), first[299_998..].to_vec())
        );
        // Nothing is behind the end, and only a part around it.
        assert_eq!(
            open.read(300_004, 10, 0, ON).unwrap(),
            (Vec::new(), Vec::new())
        );
        assert_eq!(open.read(300_002, 10, 0, ON).unwrap().0, b"re");
        file.set_len(300_001).unwrap();
        assert_eq!(
            open.read(300_004, 0, 4, ON).unwrap(),
            (Vec::new(), b"m".to_vec())
        );

        // The name goes to another file: the open one is still there.
        fs::rename(&path, remote.path("app.log.1")).unwrap();
        let (now, there) = open.look(ON).unwrap();
        assert_eq!(now.size, Some(300_001));
        assert!(matches!(there, Err(Error::NoSuchFile)), "{there:?}");
        remote.write("app.log", b"new");
        let (now, there) = open.look(ON).unwrap();
        assert_eq!((now.size, there.unwrap().size), (Some(300_001), Some(3)));

        // A pipe would hold up everybody.
        let pipe = remote.path("pipe");
        nix::unistd::mkfifo(&pipe, nix::sys::stat::Mode::S_IRWXU).unwrap();
        for path in [&pipe, &remote.path("")] {
            let error = files.open(path, ON).err().unwrap();
            assert_eq!(error.to_string(), "Not a regular file");
        }
        files.cut();
        assert!(matches!(open.look(ON), Err(Error::Gone)));
        assert!(matches!(open.read(0, 1, 0, ON), Err(Error::Gone)));
    }

    #[test]
    fn what_is_there_is_told() {
        let Some(remote) = Remote::new() else {
            return;
        };
        let files = remote.files();
        let file = remote.write("file", b"text");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        symlink("file", remote.path("link")).unwrap();
        fs::create_dir(remote.path("folder")).unwrap();
        let own = fs::metadata(&file).unwrap();
        let found = files.look(&file, ON).unwrap();
        assert_eq!(found.owner, Some((own.uid(), own.gid())));
        assert_eq!(found.permissions(), Some(0o640));
        assert_eq!(found.times.unwrap().1, own.mtime() as u32);
        assert!(files.look(&remote.path("link"), ON).unwrap().is_link());
        let through = files.look_through(&remote.path("link"), ON).unwrap();
        assert_eq!(through, found);
        assert!(files.look(&remote.path("folder"), ON).unwrap().is_folder());
        assert_eq!(files.resolve(&remote.path("link"), ON).unwrap(), file);
        assert!(files.home(ON).unwrap().is_absolute());
        assert!(files.space(&file, ON).unwrap().unwrap() > 0);
        let missing = files.look(&remote.path("missing"), ON);
        assert!(matches!(missing, Err(Error::NoSuchFile)));
        let not_text = files.read(&remote.path("folder"), 1, &mut |_, _| Ok(()), ON);
        assert_eq!(not_text.unwrap_err().to_string(), "Failure");
    }

    #[test]
    fn a_folder_lists_its_names_and_nothing_else() {
        let Some(remote) = Remote::new() else {
            return;
        };
        let files = remote.files();
        let list = |most: usize| {
            let mut names = Vec::new();
            let mut each = |name: Name| {
                assert!(!name.line.is_empty());
                names.push(name.name.into_vec());
                names.len() < most
            };
            files.list(&remote.folder, &mut each, ON).unwrap();
            names.sort();
            names
        };
        assert!(list(9).is_empty());
        let mut expected: Vec<Vec<u8>> = (0..1000).map(|at| format!("{at}").into()).collect();
        expected.extend([
            b"-rf".to_vec(),
            b" a 'b' ".to_vec(),
            b"line\nbreak".to_vec(),
        ]);
        #[cfg(target_os = "linux")]
        expected.push(b"\xff\xfe".to_vec());
        for name in &expected {
            remote.write(OsStr::from_bytes(name), b"");
        }
        expected.sort();
        assert_eq!(list(usize::MAX), expected);
        assert_eq!(list(500).len(), 500);
        let missing = files.list(&remote.path("missing"), &mut |_| true, ON);
        assert!(matches!(missing, Err(Error::NoSuchFile)));
    }

    /// Many folders are listed at once, each with all of its names. One that
    /// can not be listed disturbs no other.
    #[test]
    fn many_folders_are_listed_at_once() {
        let Some(remote) = Remote::new() else {
            return;
        };
        let mut folders = Vec::new();
        for at in 0..40 {
            let folder = remote.path(format!("folder {at}"));
            fs::create_dir(&folder).unwrap();
            for name in 0..at * 20 {
                fs::write(folder.join(format!("{name}")), "").unwrap();
            }
            folders.push(folder);
        }
        folders.insert(7, remote.path("missing"));
        let mut found = vec![0; folders.len()];
        let mut ends = vec![None; folders.len()];
        remote
            .files()
            .list_all(
                &folders,
                &mut |at, _| {
                    found[at] += 1;
                    // Of the last one the first ten are enough.
                    at != 40 || found[at] < 10
                },
                &mut |at, end| ends[at] = Some(end.map_err(|error| error.to_string())),
                ON,
            )
            .unwrap();
        for (at, end) in ends.iter().enumerate() {
            let (count, expected) = match at {
                7 => (0, Err("No such file".into())),
                40 => (10, Ok(())),
                at => ((at - usize::from(at > 7)) * 20, Ok(())),
            };
            assert_eq!((found[at], end.as_ref()), (count, Some(&expected)), "{at}");
        }
    }

    #[test]
    fn many_paths_are_asked_about_at_once() {
        let Some(remote) = Remote::new() else {
            return;
        };
        let files = remote.files();
        fs::create_dir(remote.path("folder")).unwrap();
        symlink("folder", remote.path("link")).unwrap();
        symlink("nowhere", remote.path("broken")).unwrap();
        let mut paths: Vec<_> = (0..200)
            .map(|at| remote.write(format!("file {at}"), b""))
            .collect();
        paths.extend(["folder", "link", "broken", "missing"].map(|name| remote.path(name)));
        let kinds = |through: bool| {
            let mut kinds = vec![String::new(); paths.len()];
            let mut found = |at: usize, found: Result<Attributes, Error>| {
                kinds[at] = match found {
                    Ok(found) if found.is_folder() => "folder".into(),
                    Ok(found) if found.is_link() => "link".into(),
                    Ok(_) => "file".into(),
                    Err(error) => error.to_string(),
                };
            };
            if through {
                files.look_through_all(&paths, &mut found, ON).unwrap();
            } else {
                files.look_all(&paths, &mut found, ON).unwrap();
            }
            assert!(kinds[..200].iter().all(|kind| kind == "file"));
            kinds.split_off(200)
        };
        assert_eq!(kinds(false), ["folder", "link", "link", "No such file"]);
        let none = "No such file";
        assert_eq!(kinds(true), ["folder", "folder", none, none]);

        let mut real = vec![None; paths.len()];
        let mut found = |at: usize, path: Result<PathBuf, Error>| real[at] = path.ok();
        files.resolve_all(&paths, &mut found, ON).unwrap();
        for at in 0..201 {
            assert_eq!(real[at].as_ref(), Some(&paths[at]));
        }
        assert_eq!(real[201], Some(remote.path("folder")));

        let paths = ["link", "missing/deep", "folder", "link/."].map(|name| remote.path(name));
        let mut places = Vec::new();
        let mut found = |at: usize, place: Result<(PathBuf, Attributes), Error>| {
            places.push((at, place.map_err(|error| error.to_string())));
        };
        files.place_all(&paths, &mut found, ON).unwrap();
        places.sort_by_key(|(at, _)| *at);
        let real = remote.path("folder");
        let kinds: Vec<_> = places
            .into_iter()
            .map(|(_, place)| place.map(|(real, found)| (real, found.is_link())))
            .collect();
        assert_eq!(
            kinds,
            [
                Ok((real.clone(), true)),
                Err("No such file".into()),
                Ok((real.clone(), false)),
                Ok((real, false)),
            ]
        );
    }

    /// What ede makes in a folder takes the place of nothing.
    #[test]
    fn entries_are_made_renamed_and_removed() {
        let mask = "umask 027;";
        let Some(remote) = Remote::with_home(mask) else {
            return;
        };
        let files = remote.files();
        let mode = |name: &str| fs::metadata(remote.path(name)).unwrap().mode() & 0o7777;
        let (file, folder) = (remote.path("file"), remote.path("folder"));
        files.make_file(&file, 0o666, ON).unwrap();
        files.make_folder(&folder, 0o777, ON).unwrap();
        // What the mask of the server leaves.
        assert_eq!((mode("file"), mode("folder")), (0o640, 0o750));
        fs::write(&file, "text").unwrap();
        assert!(files.make_file(&file, 0o666, ON).is_err());
        assert!(files.make_folder(&folder, 0o777, ON).is_err());
        assert!(files.make_folder(&file, 0o777, ON).is_err());

        let other = remote.write("other", b"other");
        assert!(files.rename(&other, &file, ON).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"text");
        files.rename(&other, &remote.path("new"), ON).unwrap();
        files.rename(&folder, &remote.path("moved"), ON).unwrap();
        assert_eq!(remote.names(), ["file", "moved", "new"]);
        // This one does take a place.
        files.respell(&remote.path("new"), &file, ON).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"other");

        let remove_folder = || {
            let mut is_gone = false;
            let mut removed = |_, end: Result<(), Error>| is_gone = end.is_ok();
            let folder = [remote.path("moved")];
            files.remove_all(&folder, true, &mut removed, ON)?;
            Ok::<_, Error>(is_gone)
        };
        let inside = remote.write("moved/inside", b"");
        symlink("../file", remote.path("moved/link")).unwrap();
        assert!(!remove_folder().unwrap());
        let paths = [inside, remote.path("moved/link"), remote.path("missing")];
        let mut ends = vec![None; paths.len()];
        let mut removed = |at: usize, end: Result<(), Error>| {
            ends[at] = Some(end.map_err(|error| error.to_string()));
        };
        files.remove_all(&paths, false, &mut removed, ON).unwrap();
        assert_eq!(
            ends,
            [Some(Ok(())), Some(Ok(())), Some(Err("No such file".into()))]
        );
        assert!(remove_folder().unwrap());
        // Only the link has gone, and not what it led to.
        assert_eq!(remote.names(), ["file"]);
    }

    /// A name that would lead out of the folder is none.
    #[test]
    fn a_name_stays_in_its_folder() {
        for name in ["", ".", "..", "../x", "/etc/passwd", "a/b", "a\0b"] {
            assert!(!is_name(name.as_bytes()), "{name:?}");
        }
        for name in ["a", "...", "..x", " ", "a\\b", "\n"] {
            assert!(is_name(name.as_bytes()), "{name:?}");
        }
        // No system has longer ones, and a broken server can send them.
        assert!(is_name(&[b'x'; NAME_BYTES]) && !is_name(&[b'x'; NAME_BYTES + 1]));
    }

    #[test]
    fn a_new_file_takes_no_name_that_is_there() {
        let Some(remote) = Remote::new() else {
            return;
        };
        let files = remote.files();
        let there = remote.write("there", b"old");
        assert!(files.create(there.clone(), 0, ON).is_err());
        let mut new = files.create(remote.path("new"), 0, ON).unwrap();
        write_all(&new, b"new").unwrap();
        new.change(
            Attributes {
                mode: Some(0o644),
                ..Attributes::default()
            },
            ON,
        )
        .unwrap();
        assert_eq!(new.look(ON).unwrap().permissions(), Some(0o644));
        new.finish(ON).unwrap();
        assert!(new.rename(&there, ON).is_err());
        assert_eq!(fs::read(&there).unwrap(), b"old");
        // It can still get another name, and goes away without one.
        new.rename(&remote.path("free"), ON).unwrap();
        drop(new);
        assert_eq!(remote.names(), ["free", "there"]);
        drop(files.create(remote.path("new"), 0, ON).unwrap());
        assert_eq!(remote.names(), ["free", "there"]);
    }

    /// Not every server removes a file that is open.
    #[test]
    fn an_unfinished_file_is_closed_before_it_is_removed() {
        let Some(remote) = Remote::with_home("set -- -e -l VERBOSE; exec 2>../log;") else {
            return;
        };
        let new = remote.path(".ede-save-1");
        drop(remote.files().create(new, 0, &|| false).unwrap());
        assert_eq!(remote.names(), [""; 0]);
        let log = fs::read_to_string(remote.path("../log")).unwrap();
        let place = |text| log.find(text).expect("it is in the log");
        assert!(place("close \"") < place("remove name"), "{log}");
    }

    /// What a connection could not remove, the next one to the same server
    /// does, before it is used. It leaves alone what is something else by then.
    #[test]
    fn an_unfinished_file_is_removed_at_the_next_login() {
        let Some(mut remote) = Remote::new() else {
            return;
        };
        let files = remote.files();
        let new: Vec<_> = ["one", "two", "three"]
            .iter()
            .map(|name| files.create(remote.path(name), 0, ON).unwrap())
            .collect();
        remote.server.stop_connections();
        assert!(matches!(next(&remote.connection), Event::Dropped(_)));
        assert!(matches!(files.look(&remote.folder, ON), Err(Error::Gone)));
        drop(new);
        assert_eq!(remote.names(), ["one", "three", "two"]);
        fs::remove_file(remote.path("two")).unwrap();
        fs::create_dir(remote.path("two")).unwrap();
        fs::remove_file(remote.path("three")).unwrap();
        remote.connect_again();
        assert_eq!(remote.names(), ["two"]);
        let left = remote.connection.files().0.files.unfinished.clone();
        assert!(lock(&left).is_empty());
    }

    /// A second login, as by [Test] in Settings, comes while a file is written.
    #[test]
    fn a_login_leaves_a_file_alone_that_is_being_written() {
        let Some(remote) = Remote::new() else {
            return;
        };
        let files = remote.files();
        let mut new = files.create(remote.path("new"), 0, ON).unwrap();
        write_all(&new, b"text").unwrap();
        let other = connect(&remote.fixture, &remote.ssh, &remote.server);
        assert_eq!(remote.names(), ["new"]);
        new.finish(ON).unwrap();
        new.rename(&remote.path("file"), ON).unwrap();
        drop((new, other));
        assert_eq!(remote.names(), ["file"]);
    }

    #[test]
    fn stopping_and_ending_leave_nobody_waiting() {
        let Some(remote) = Remote::new() else {
            return;
        };
        let files = remote.files();
        let path = remote.write("file", &text(3_000_000));
        let calls = std::cell::Cell::new(0);
        let stop = || {
            calls.set(calls.get() + 1);
            calls.get() > 5
        };
        let read = files.read(&path, 3_000_000, &mut |_, _| Ok(()), &stop);
        assert!(matches!(read, Err(Error::Stopped)));
        // The connection is as good as before.
        assert!(read_all(&files, &path, 3_000_000).unwrap().is_some());

        let mut count = 0;
        let mut take = |_: u64, _: &[u8]| {
            count += 1;
            if count == 3 {
                remote.server.stop_connections();
            }
            thread::sleep(Duration::from_millis(1));
            Ok(())
        };
        let started = Instant::now();
        let read = files.read(&path, 3_000_000, &mut take, ON);
        assert!(matches!(read, Err(Error::Gone)) || read.is_ok());
        assert!(matches!(files.home(ON), Err(Error::Gone)));
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    /// Several threads at a time do not disturb each other.
    #[test]
    fn many_ask_at_the_same_time() {
        let Some(remote) = Remote::new() else {
            return;
        };
        let texts: Vec<_> = (1..5).map(|at| text(at * 700_000)).collect();
        thread::scope(|scope| {
            for (at, text) in texts.iter().enumerate() {
                let path = remote.write(at.to_string(), text);
                let files = remote.files();
                scope.spawn(move || {
                    let read = read_all(&files, &path, text.len() as u64).unwrap();
                    assert!(read.unwrap() == *text);
                });
            }
            let files = remote.files();
            for _ in 0..50 {
                assert!(files.look(&remote.folder, ON).unwrap().is_folder());
            }
        });
    }

    #[test]
    fn the_words_of_a_server_are_made_safe() {
        let refused = |code: u32, text: &str| {
            Error::from(Refused {
                code,
                text: text.into(),
            })
            .to_string()
        };
        assert_eq!(refused(2, "Saved"), "No such file");
        assert_eq!(refused(3, "Saved"), "Permission denied");
        assert_eq!(refused(4, ""), "Failure (4)");
        assert_eq!(refused(8, ""), "The server cannot do that");
        assert_eq!(refused(4, "a\x1b[2J\nb\u{202e}\r"), "a[2J b");
        assert_eq!(refused(4, &"x".repeat(999)).len(), REASON);
    }

    /// A server that answers with `answer` as soon as ede asked for something.
    fn answers(answer: &str, silence: Duration) -> (Fixture, Connection) {
        let mut fixture = stand_in(&format!("greet; head -c 10 >&2; {answer}; serve"));
        fixture.silence = silence;
        let web1 = login("web1", config([target("web1")]));
        let connection = fixture.ssh().connect(web1).unwrap();
        assert!(!logged_in(&connection));
        (fixture, connection)
    }

    #[test]
    fn a_server_that_answers_nonsense_is_left() {
        for answer in [
            // 300 KiB.
            r"printf '\0\4\260\0'",
            // The number of no request.
            r"printf '\0\0\0\11\145\0\0\0\11\0\0\0\4'",
            // The type of the answer to another request.
            r"printf '\0\0\0\11\146\0\0\0\0\0\0\0\0'",
        ] {
            let (_fixture, connection) = answers(answer, Duration::from_secs(60));
            let files = connection.files();
            assert!(matches!(files.look(Path::new("/x"), ON), Err(Error::Gone)));
            match next(&connection) {
                Event::Ended(Outcome::NotUnderstood) => {}
                other => panic!("{answer}: {other:?}"),
            }
        }
    }

    /// A path takes room for as long as it is kept, and no system has longer ones.
    #[test]
    fn a_path_has_an_end() {
        let path = |length: usize| {
            let mut name = b"/".to_vec();
            name.resize(length, b'x');
            let name = std::ffi::OsString::from_vec(name);
            let attributes = Attributes::default();
            full_path(Answer::Names(vec![Name {
                name,
                line: Vec::new(),
                attributes,
            }]))
        };
        assert_eq!(path(4095).unwrap().as_os_str().len(), 4095);
        for length in [4096, 200_000] {
            let refused = path(length).unwrap_err();
            assert_eq!(refused.to_string(), "The server gave no full path");
        }
    }

    /// What a listing of a folder gives when the server answers with `first`, and
    /// with `rest` when it is asked for more: names, or that there are none. `enough`
    /// says after which name the caller wants no more.
    fn list(
        first: &[&str],
        rest: [Option<&str>; LISTS],
        enough: &str,
    ) -> Result<Vec<String>, Error> {
        let number = |number: usize| u32::try_from(number).unwrap().to_be_bytes();
        let text = |text: &str| [&number(text.len()), text.as_bytes()].concat();
        let packet = |kind: u8, request: usize, rest: &[u8]| {
            let length = number(1 + 4 + rest.len());
            [&length, &[kind][..], &number(request), rest].concat()
        };
        let names = |names: &[&str]| {
            let of_name = |name: &&str| [text(name), text("line"), number(0).to_vec()].concat();
            let listed: Vec<_> = names.iter().map(of_name).collect();
            [&number(names.len()), &*listed.concat()].concat()
        };
        let end = [&number(1), &*text(""), &text("")].concat();
        let rest = (2..).zip(rest).map(|(at, name)| match name {
            Some(name) => packet(104, at, &names(&[name])),
            None => packet(101, at, &end),
        });
        // Each answer comes when what it answers is there: the greeting and
        // the request for the folder, one for names, and those for more.
        let fixture = stand_in(&format!(
            "take() {{ dd bs=1 count=$1 >/dev/null 2>&1; }}\n\
             greet; take 24; cat \"$0.1\"; take 14; cat \"$0.2\"; take {}; cat \"$0.3\"; serve",
            14 * LISTS
        ));
        let answers = [
            packet(102, 0, &text("h")),
            packet(104, 1, &names(first)),
            rest.collect::<Vec<_>>().concat(),
        ];
        for (at, answer) in (1..).zip(answers) {
            fs::write(fixture.root().join(format!("ssh.{at}")), answer).unwrap();
        }
        let web1 = login("web1", config([target("web1")]));
        let connection = fixture.ssh().connect(web1).unwrap();
        assert!(!logged_in(&connection));
        let mut found = Vec::new();
        let mut each = |name: Name| {
            found.push(name.name.into_string().unwrap());
            found.last().unwrap() != enough
        };
        let listed = connection.files().list(Path::new("/x"), &mut each, ON);
        listed.map(|()| found)
    }

    /// A listing with names that nothing in the folder can have, and one that
    /// has nothing else and could go on for ever.
    #[test]
    fn a_listing_stays_in_its_folder_and_has_an_end() {
        let list = |names: &[&str]| list(names, [None; LISTS], "");
        let names = [".", "..", "", "../x", "/etc/passwd", "a/b", "a\0b", "a"];
        assert_eq!(list(&names).unwrap(), ["a"]);
        let endless = list(&["."; NO_NAMES + 1]).unwrap_err();
        assert_eq!(endless.to_string(), "The server sent another answer");
    }

    /// A server may answer the requests for more names in any order, so names can
    /// come after the end. A file whose name is missing could be written over.
    #[test]
    fn names_after_the_end_of_a_listing_count() {
        let mut rest = [None; LISTS];
        rest[1] = Some("A");
        assert_eq!(list(&["a"], rest, "").unwrap(), ["a", "A"]);
        rest[2] = Some("b");
        assert_eq!(list(&["a"], rest, "").unwrap(), ["a", "A", "b"]);
        // Nobody asked for more than these.
        assert_eq!(list(&["a"], rest, "A").unwrap(), ["a", "A"]);
    }

    /// The server is there, but its file transfer hangs.
    #[test]
    fn a_server_that_answers_nothing_is_left() {
        let (_fixture, connection) = answers(":", Duration::from_millis(300));
        // Nothing was asked: the connection stays.
        thread::sleep(Duration::from_millis(600));
        assert!(connection.event().is_none());
        let files = connection.files();
        let started = Instant::now();
        assert!(matches!(files.look(Path::new("/x"), ON), Err(Error::Gone)));
        assert!(started.elapsed() >= Duration::from_millis(300));
        match next(&connection) {
            Event::Dropped(reason) => assert_eq!(reason, "the server stopped answering"),
            other => panic!("{other:?}"),
        }
        assert!(Instant::now() < deadline());
    }

    /// The user wants to survive a longer gap, so `ssh` keeps the connection.
    #[test]
    fn a_silent_server_is_left_no_sooner_than_ssh_leaves_it() {
        let mut fixture = stand_in("greet; serve");
        let values = "serveraliveinterval 1\nserveralivecountmax 1\n";
        fs::write(fixture.root().join("ssh.values"), values).unwrap();
        fixture.silence = Duration::from_millis(100);
        let web1 = login("web1", config([target("web1")]));
        let connection = fixture.ssh().connect(web1).unwrap();
        assert!(!logged_in(&connection));
        let started = Instant::now();
        let looked = connection.files().look(Path::new("/x"), ON);
        assert!(matches!(looked, Err(Error::Gone)));
        assert!(started.elapsed() >= Duration::from_secs(2));
    }

    #[test]
    fn a_server_that_can_do_less_says_so() {
        let options = "Subsystem sftp internal-sftp -P posix-rename,fsync,statvfs,limits\n";
        let Some(remote) = Remote::with(|_| options.into()) else {
            return;
        };
        let files = remote.files();
        assert!(!files.can_replace().unwrap());
        assert!(files.space(&remote.folder, ON).unwrap().is_none());
        let mut new = files.create(remote.path("new"), 0, ON).unwrap();
        write_all(&new, b"new").unwrap();
        new.finish(ON).unwrap();
        new.rename(&remote.path("file"), ON).unwrap();
        assert_eq!(remote.names(), ["file"]);
    }
}
