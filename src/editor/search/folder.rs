//! The Current session search of a folder session's unopened files.
//!
//! A [`Scan`] walks the opened folder on its own thread, in tree order
//! (folders first, names ignoring case, depth-first), and searches every
//! file that is not open in a tab of the session. Open tabs are searched by
//! the tab search instead, on their unsaved text.
//!
//! The walk follows the side panel's rules: symlinks resolve at most
//! [`HOP_LIMIT`](crate::app::folder::tree::HOP_LIMIT) links deep and may
//! lead outside the folder, and hidden names (starting with `.`) are skipped
//! when **Show hidden files** is off. A folder is walked once, at its first
//! path in tree order: a link that leads back to a folder being walked (a
//! loop) or to one already walked is skipped. Entries named `.git` (the
//! folder, or the pointer file of a linked worktree or a submodule) are
//! always skipped, also when a link with another name leads into a `.git`
//! folder.
//!
//! Each file is read once, at most [`Limits::size`] bytes, and matched in
//! memory with [`Literal::find_in`]. Only the match positions and short
//! previews (with the exact matched text) are kept, never the file's text. Results
//! appear in [`Progress`] as each file finishes, and cancellation stops the
//! walk at the next file or candidate.
//!
//! A folder on a server is searched by [`server`](super::server), with the
//! same types and the same rules.
use crate::{
    app::folder::tree::{self, Identity, Kind, Link},
    document::{Cancellation, Error},
    search::{Literal, Query},
    ssh::address::Server,
};
use std::{
    collections::HashSet,
    ffi::OsStr,
    fs::File,
    io::Read,
    ops::Range,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(crate) use crate::text::grouped;

/// Bytes at the start of a file checked for a NUL byte, which marks it as binary.
const SNIFF: usize = 8 << 10;

/// Characters measured for a match's column between checks for cancellation.
const CANCEL_INTERVAL: usize = 4096;

/// The folder a Current session search covers and how its tree is shown.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Scope {
    /// The opened folder (absolute).
    pub(crate) root: PathBuf,
    /// The side panel's **Show hidden files** choice.
    pub(crate) show_hidden: bool,
    /// The server that has the folder, when it is not on this computer.
    pub(crate) server: Option<Server>,
}

/// Bounds of one scan. Production uses [`Limits::default`]; tests shrink them.
#[derive(Clone, Debug)]
pub(crate) struct Limits {
    /// Files examined before the walk stops (100,000). A file left to its
    /// tab or reached a second time through a link is not counted.
    pub(crate) files: u64,
    /// Largest file searched, in bytes (16 MiB).
    pub(crate) size: u64,
    /// Matches kept with previews for the results list across all files
    /// (10,000). Counts stay exact beyond it.
    pub(crate) rows: usize,
    /// Bytes of names and paths that the walk of a folder on a server takes
    /// (128 MiB), because a server can go on for ever.
    pub(crate) names: usize,
    /// Tests only: the walk takes one message before each file, so a test
    /// can hold the scan at a known point.
    #[cfg(test)]
    pub(crate) step: Option<Arc<Mutex<std::sync::mpsc::Receiver<()>>>>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            files: 100_000,
            size: 16 << 20,
            rows: 10_000,
            names: 128 << 20,
            #[cfg(test)]
            step: None,
        }
    }
}

/// One match in an unopened file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Hit {
    /// Logical byte range, as a tab of the file would have it (a leading
    /// UTF-8 BOM is not counted).
    pub(crate) range: Range<u64>,
    /// One-based line.
    pub(crate) line: u64,
    /// One-based cell column, with tabs at every fourth cell.
    pub(crate) column: u64,
    /// Escaped preview before the match, with `…` when the line was cut.
    pub(crate) before: String,
    /// The escaped match.
    pub(crate) matched: String,
    /// Escaped preview after the match, with `…` when the line was cut.
    pub(crate) after: String,
    /// The exact matched text, to check that the match is still there when
    /// the file is opened.
    pub(crate) exact: Box<str>,
}

/// The matches found in one unopened file.
#[derive(Debug)]
pub(crate) struct FileMatches {
    /// The file's path as walked (the root joined with `relative`).
    pub(crate) path: PathBuf,
    /// The root-relative path for display, with control characters replaced.
    pub(crate) label: Arc<str>,
    /// What tells the file from others: a tab opened on it later through
    /// another path (a link) is recognized as the same file.
    pub(crate) identity: Option<Identity>,
    /// Every match in the file.
    pub(crate) count: u64,
    /// The text of every match, unless they differ in upper and lower case.
    same: Option<Box<str>>,
    /// The first matches, within the scan's row budget.
    pub(crate) hits: Vec<Hit>,
}

impl FileMatches {
    /// Whether it changes the file to put `replacement` in the place of every
    /// match.
    pub(super) fn changes(&self, replacement: &str) -> bool {
        self.same.as_deref() != Some(replacement)
    }
}

/// Files not searched, by reason.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Skipped {
    /// A NUL byte in the file.
    pub(crate) binary: u64,
    /// Larger than [`Limits::size`].
    pub(crate) large: u64,
    /// Not UTF-8 text.
    pub(crate) encoding: u64,
    /// Sockets, FIFOs, devices.
    pub(crate) special: u64,
    /// Files, folders and links that could not be read.
    pub(crate) unreadable: u64,
}

/// Why the text of a file was not searched.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Left {
    Binary,
    Large,
    Encoding,
    Special,
    Unreadable,
}

impl Skipped {
    /// Count a file that was left out.
    pub(crate) fn add(&mut self, left: Left) {
        let count = match left {
            Left::Binary => &mut self.binary,
            Left::Large => &mut self.large,
            Left::Encoding => &mut self.encoding,
            Left::Special => &mut self.special,
            Left::Unreadable => &mut self.unreadable,
        };
        *count += 1;
    }

    pub(crate) fn add_all(&mut self, more: &Self) {
        self.binary += more.binary;
        self.large += more.large;
        self.encoding += more.encoding;
        self.special += more.special;
        self.unreadable += more.unreadable;
    }

    /// One summary line per reason with a count, for Search Details.
    pub(crate) fn lines(&self) -> Vec<String> {
        [
            (self.binary, "binary"),
            (self.large, "larger than 16 MiB"),
            (self.encoding, "not UTF-8 text"),
            (self.special, "not regular files"),
            (self.unreadable, "unreadable"),
        ]
        .into_iter()
        .filter(|(count, _)| *count != 0)
        .map(|(count, reason)| {
            format!(
                "Skipped {} {}: {reason}",
                grouped(count),
                plural(count, "file", "files")
            )
        })
        .collect()
    }
}

/// Why the last files of a folder were not searched.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Limit {
    /// The walk stopped at [`Limits::files`].
    Walked,
    /// The walk stopped at [`Limits::names`].
    Names,
    /// The server's `grep` named so many files that could have a match, and
    /// was not asked for more.
    Picked(u64),
}

impl Limit {
    pub(crate) fn notice(self) -> String {
        match self {
            Self::Walked => format!(
                "Searched the first {} files",
                grouped(Limits::default().files)
            ),
            Self::Names => "Stopped: too many or too long names in the folder".into(),
            Self::Picked(files) => format!(
                "Stopped after {} {} with a possible match",
                grouped(files),
                plural(files, "file", "files")
            ),
        }
    }
}

/// How a scan comes to the files that it reads.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Way {
    /// It walks a folder of this computer.
    #[default]
    Here,
    /// The programs of the server still look for the files.
    Picking,
    /// The programs of the server have picked them.
    Picked,
    /// It walks the folder of a server and reads every file.
    Every,
}

/// When a scan had no connection to the server.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Cut {
    /// Already at its start: nothing was searched.
    Before,
    /// It ended while the scan went on.
    During,
}

/// What a scan has found so far, shared with the search coordinator.
#[derive(Debug, Default)]
pub(crate) struct Progress {
    /// Files with at least one match, in tree order.
    pub(crate) files: Vec<Arc<FileMatches>>,
    /// Files examined so far (searched or skipped), each counted once.
    pub(crate) examined: u64,
    /// The files and folders left out so far, by reason.
    pub(crate) skipped: Skipped,
    /// Later files were not searched.
    pub(crate) limited: Option<Limit>,
    pub(crate) way: Way,
    /// Files and folders that the programs of the server could not look at.
    pub(crate) unread: u64,
    /// The programs of the server ended before they had looked at everything.
    pub(crate) is_part: bool,
    /// There was no connection for all or a part of it.
    pub(crate) cut: Option<Cut>,
    /// Some matches are counted but not listed (see [`Limits::rows`]).
    pub(crate) truncated: bool,
    /// The folder could not be listed; nothing was searched.
    pub(crate) error: Option<String>,
    /// The walk ended, completely or not.
    pub(crate) done: bool,
    /// The walk reached the end of the folder (or its file limit).
    pub(crate) complete: bool,
    /// The walk was cancelled before it completed.
    pub(crate) cancelled: bool,
}

/// A running or finished scan of one folder for one query.
pub(crate) struct Scan {
    /// Stops the walk at its next folder entry, match candidate or stretch
    /// of column measurement; shared with the walk's thread.
    pub(crate) cancel: Cancellation,
    progress: Arc<Mutex<Progress>>,
    handle: Option<JoinHandle<()>>,
}

impl Scan {
    /// Start scanning `scope` for `query` on a new thread. Files at
    /// `open` (paths of the session's tabs) are left to the tab search.
    pub(crate) fn start(
        scope: Scope,
        query: &Query,
        open: Vec<PathBuf>,
        limits: Limits,
    ) -> Result<Self, Error> {
        let literal = query.compile()?;
        Self::spawn(literal, limits, Way::Here, move |search| {
            Walk {
                scope,
                open,
                search,
            }
            .run(&mut Searched::new());
        })
    }

    /// Let `walk` search on a new thread.
    pub(super) fn spawn(
        literal: Literal,
        limits: Limits,
        way: Way,
        walk: impl FnOnce(Search) + Send + 'static,
    ) -> Result<Self, Error> {
        let cancel = Cancellation::default();
        let progress = Arc::new(Mutex::new(Progress {
            way,
            ..Progress::default()
        }));
        let search = Search {
            literal,
            limits,
            cancel: cancel.clone(),
            progress: progress.clone(),
            rows: AtomicUsize::new(0),
        };
        let handle = thread::Builder::new()
            .name("ede-search-folder".into())
            .spawn({
                let cancel = cancel.clone();
                let progress = progress.clone();
                move || {
                    walk(search);
                    let mut progress = lock(&progress);
                    progress.cancelled = cancel.is_cancelled() && !progress.complete;
                    progress.done = true;
                }
            })?;
        Ok(Self {
            cancel,
            progress,
            handle: Some(handle),
        })
    }

    /// The scan of a folder whose server is not connected. It has ended.
    pub(super) fn not_connected() -> Self {
        Self {
            cancel: Cancellation::default(),
            progress: Arc::new(Mutex::new(Progress {
                cut: Some(Cut::Before),
                done: true,
                ..Progress::default()
            })),
            handle: None,
        }
    }

    /// Run `read` on the progress so far.
    pub(crate) fn read<T>(&self, read: impl FnOnce(&Progress) -> T) -> T {
        read(&lock(&self.progress))
    }

    /// Stop the walk; what was found so far stays readable.
    pub(crate) fn stop(&self) {
        self.cancel.cancel();
    }

    /// Stop and wait for the thread, for shutdown and tests.
    pub(crate) fn join(&mut self) {
        self.cancel.cancel();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }

    /// Wait for the walk to finish without cancelling it (tests).
    #[cfg(test)]
    pub(crate) fn wait(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.join().unwrap();
        }
    }
}

/// Lock the shared progress. A poisoned lock is still read: the walk only
/// appends to it, so what a panicked walk left behind is consistent.
pub(super) fn lock(progress: &Mutex<Progress>) -> std::sync::MutexGuard<'_, Progress> {
    progress.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// The message shown when the root cannot be listed, as in the side panel.
pub(crate) fn root_message(root: &Path, error: &str) -> String {
    let root = crate::text::safe(&root.to_string_lossy());
    if error == tree::NOT_FOUND {
        format!("Folder not found: {root}")
    } else {
        format!("{error}: {root}")
    }
}

/// `one` when `count` is 1, otherwise `many`.
pub(crate) fn plural(count: u64, one: &'static str, many: &'static str) -> &'static str {
    if count == 1 { one } else { many }
}

/// One folder being walked: its path, root-relative path and remaining entries.
struct Level {
    path: PathBuf,
    relative: PathBuf,
    entries: std::vec::IntoIter<tree::Entry>,
}

/// What every scan has on its thread: what to look for, within which bounds,
/// and where to report. [`Scan::spawn`] builds it.
pub(super) struct Search {
    /// The compiled query.
    pub(super) literal: Literal,
    pub(super) limits: Limits,
    /// Set by [`Scan::stop`] and [`Scan::join`].
    pub(super) cancel: Cancellation,
    /// Results and counters, read by the coordinator while the walk runs.
    pub(super) progress: Arc<Mutex<Progress>>,
    /// Hits kept so far against [`Limits::rows`].
    rows: AtomicUsize,
}

/// The matches in one text.
pub(super) struct Matches {
    pub(super) count: u64,
    /// The text of all of them, when it is the same.
    same: Option<Box<str>>,
    /// The first ones.
    pub(super) hits: Vec<Hit>,
}

/// Search `text`, and describe the first `rows` matches. `None` when the scan
/// was cancelled meanwhile.
pub(super) fn search_text(
    literal: &Literal,
    text: &str,
    rows: usize,
    cancel: &Cancellation,
) -> Option<Matches> {
    let mut hits = Vec::new();
    let mut lines = Lines::default();
    let mut cancelled = false;
    let mut first = None;
    let mut is_same = true;
    let count = literal.find_in(text, cancel, |range| {
        let matched = &text[range.clone()];
        is_same = is_same && *first.get_or_insert(matched) == matched;
        if hits.len() < rows {
            match hit(text, range, &mut lines, cancel) {
                Some(hit) => hits.push(hit),
                None => cancelled = true,
            }
        }
        !cancelled
    });
    let count = count.ok().filter(|_| !cancelled)?;
    let same = first.filter(|_| is_same).map(Box::from);
    Some(Matches { count, same, hits })
}

/// The walk of a folder of this computer. [`Scan::start`] builds it and calls
/// [`Walk::run`] once.
struct Walk {
    /// The folder to walk and whether hidden names are included.
    scope: Scope,
    /// Paths of the session's tabs, which the tab search covers. Taken by
    /// [`Walk::run`].
    open: Vec<PathBuf>,
    search: Search,
}

/// Files already searched: a file reached again through a link is not searched
/// (or replaced) twice.
type Searched = HashSet<Identity>;

/// What reading one file found.
pub(super) enum Outcome {
    Searched(Option<FileMatches>),
    Skipped(Left),
    /// Open in a tab, where the tab search covers it, or already searched
    /// at an earlier path. Not counted as examined.
    Covered,
    /// The scan was cancelled while the file was being searched.
    Cancelled,
}

/// Whether the link at `path` leads into a `.git` folder, which the walk
/// skips however it is reached. A `.git` folder holding the opened folder
/// (`root_real`, resolved) does not count: the user chose to search there.
fn into_git(path: &Path, root_real: Option<&Path>) -> bool {
    std::fs::canonicalize(path).is_ok_and(|real| is_in_git(&real, root_real))
}

/// Whether the full path `real` is that of a `.git` folder or of something in
/// one, other than one that holds the opened folder.
pub(super) fn is_in_git(real: &Path, root_real: Option<&Path>) -> bool {
    let mut prefix = PathBuf::new();
    for component in real.components() {
        prefix.push(component);
        if component.as_os_str() == ".git"
            && !root_real.is_some_and(|root| root.starts_with(&prefix))
        {
            return true;
        }
    }
    false
}

impl Search {
    /// Take in what became of the next file, in tree order. False when the
    /// scan has ended.
    pub(super) fn publish(&self, outcome: Outcome) -> bool {
        let mut progress = lock(&self.progress);
        match outcome {
            Outcome::Cancelled => return false,
            // Counting these would let links to files already searched use up
            // the file limit.
            Outcome::Covered => return true,
            Outcome::Skipped(left) => progress.skipped.add(left),
            Outcome::Searched(None) => {}
            Outcome::Searched(Some(mut found)) => {
                found.hits.truncate(self.rows_left());
                self.rows.fetch_add(found.hits.len(), Ordering::Relaxed);
                progress.truncated |= found.count > found.hits.len() as u64;
                progress.files.push(Arc::new(found));
            }
        }
        progress.examined += 1;
        true
    }

    /// How many more matches the list has room for.
    pub(super) fn rows_left(&self) -> usize {
        self.limits.rows - self.rows.load(Ordering::Relaxed)
    }

    /// Whether so many files were examined that no more are.
    pub(super) fn is_at_limit(&self) -> bool {
        lock(&self.progress).examined >= self.limits.files
    }

    /// The scan is over. Later files were left out when there is a limit.
    pub(super) fn complete(&self, limited: Option<Limit>) {
        let mut progress = lock(&self.progress);
        progress.limited = limited;
        progress.complete = true;
    }

    pub(super) fn fail(&self, root: &Path, error: &str) {
        lock(&self.progress).error = Some(root_message(root, error));
    }
}

impl Walk {
    /// Walk the folder in tree order and search every file not covered by
    /// a tab, publishing each file's matches to [`Progress`] as it finishes.
    ///
    /// Returns when the folder is exhausted or the file limit is reached
    /// (both set [`Progress::complete`]), when the root cannot be listed
    /// ([`Progress::error`]), or when the scan is cancelled. `searched`
    /// collects the identity of every file read, so one reached again
    /// through a link is searched once.
    fn run(&mut self, searched: &mut Searched) {
        let root = match tree::list_contents(&self.scope.root) {
            Ok(contents) => contents,
            Err(error) => {
                self.search.fail(&self.scope.root, &error);
                return;
            }
        };
        // Files open in tabs are recognized by path and by identity, so a
        // file reached through a link is not searched twice either.
        let open = std::mem::take(&mut self.open);
        let open_files: HashSet<Identity> = open
            .iter()
            .filter_map(|path| std::fs::metadata(path).ok())
            .map(|metadata| identity(&metadata))
            .collect();
        let open_paths: HashSet<PathBuf> = open.into_iter().collect();
        let root_real = std::fs::canonicalize(&self.scope.root).ok();
        // Every folder listed so far, by identity. A link back to a folder
        // still being walked would loop, and one to a folder already walked
        // would only find files that were searched at their first path, so
        // neither is listed again. Without this, a folder linked from many
        // places is walked once for every path that leads to it.
        let mut walked: HashSet<Identity> = root.stamp.into_iter().map(|s| s.identity).collect();
        let mut stack = vec![Level {
            path: self.scope.root.clone(),
            relative: PathBuf::new(),
            entries: root.entries.into_iter(),
        }];
        while let Some(level) = stack.last_mut() {
            if self.search.cancel.is_cancelled() {
                return;
            }
            let Some(entry) = level.entries.next() else {
                stack.pop();
                continue;
            };
            if !self.scope.show_hidden && entry.name.as_bytes().first() == Some(&b'.') {
                continue;
            }
            // Git metadata, whatever its kind: the folder of a repository,
            // or the file that points a linked worktree or a submodule at
            // one. Replace All must never rewrite either.
            if entry.name == OsStr::new(".git") {
                continue;
            }
            let path = level.path.join(&entry.name);
            let relative = level.relative.join(&entry.name);
            match entry.kind {
                Kind::Folder => {
                    if entry.link.is_some() && into_git(&path, root_real.as_deref()) {
                        continue;
                    }
                    if matches!(&entry.link, Some(Link::Resolved(Some(id))) if walked.contains(id))
                    {
                        continue;
                    }
                    match tree::list_contents(&path) {
                        Ok(contents) => {
                            // The identity read with the listing decides: a
                            // folder without one cannot be recognized and is
                            // walked wherever it is met.
                            let identity = contents.stamp.map(|stamp| stamp.identity);
                            if identity.is_some_and(|id| !walked.insert(id)) {
                                continue;
                            }
                            stack.push(Level {
                                path,
                                relative,
                                entries: contents.entries.into_iter(),
                            });
                        }
                        Err(_) => lock(&self.search.progress).skipped.unreadable += 1,
                    }
                }
                Kind::File | Kind::Special => {
                    if entry.link.is_some() && into_git(&path, root_real.as_deref()) {
                        continue;
                    }
                    if self.search.is_at_limit() {
                        self.search.complete(Some(Limit::Walked));
                        return;
                    }
                    #[cfg(test)]
                    if let Some(step) = &self.search.limits.step {
                        let _ = step.lock().map(|step| step.recv());
                    }
                    let outcome = match (&entry.kind, &entry.link) {
                        (Kind::Special, Some(link)) if link.problem().is_some() => {
                            Outcome::Skipped(Left::Unreadable)
                        }
                        (Kind::Special, _) => Outcome::Skipped(Left::Special),
                        _ if open_paths.contains(path.as_path()) => Outcome::Covered,
                        _ => self.search(&path, &relative, &open_files, searched),
                    };
                    if !self.search.publish(outcome) {
                        return;
                    }
                }
            }
        }
        self.search.complete(None);
    }

    /// Read and search one file.
    fn search(
        &self,
        path: &Path,
        relative: &Path,
        open: &HashSet<Identity>,
        searched: &mut Searched,
    ) -> Outcome {
        // Non-blocking, so a FIFO that replaced a listed file cannot hang
        // the walk (or shutdown, which waits for it).
        let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::fcntl::OFlag::O_NONBLOCK.bits())
            .open(path)
        else {
            return Outcome::Skipped(Left::Unreadable);
        };
        let Ok(metadata) = file.metadata() else {
            return Outcome::Skipped(Left::Unreadable);
        };
        if !metadata.is_file() {
            return Outcome::Skipped(Left::Special);
        }
        let identity = identity(&metadata);
        if open.contains(&identity) || !searched.insert(identity.clone()) {
            return Outcome::Covered;
        }
        let search = &self.search;
        let text = match read_text(&file, search.limits.size) {
            Ok(text) => text,
            Err(left) => return Outcome::Skipped(left),
        };
        let rows = search.rows_left();
        let Some(found) = search_text(&search.literal, &text, rows, &search.cancel) else {
            return Outcome::Cancelled;
        };
        Outcome::Searched(found.of_file(path, relative, identity))
    }
}

/// What tells a file of this computer from others.
pub(in crate::editor) fn identity(metadata: &std::fs::Metadata) -> Identity {
    Identity::Here(metadata.dev(), metadata.ino())
}

impl Matches {
    /// What the results say about the file with this text, if it has any.
    pub(super) fn of_file(
        self,
        path: &Path,
        relative: &Path,
        identity: Identity,
    ) -> Option<FileMatches> {
        (self.count != 0).then(|| FileMatches {
            path: path.to_path_buf(),
            label: tree::display_name(relative.as_os_str()).into(),
            identity: Some(identity),
            count: self.count,
            same: self.same,
            hits: self.hits,
        })
    }
}

/// The text of `file` by the rules of opening a file: UTF-8 with an optional
/// BOM, which is not part of the text, no UTF-16 or UTF-32 marks, and no NUL
/// bytes anywhere. A file of more than `limit` bytes is not read.
pub(super) fn read_text(file: &File, limit: u64) -> Result<String, Left> {
    let length = file.metadata().map_err(|_| Left::Unreadable)?.len();
    if length > limit {
        return Err(Left::Large);
    }
    let mut bytes = Vec::with_capacity(length as usize);
    if file.take(limit + 1).read_to_end(&mut bytes).is_err() {
        return Err(Left::Unreadable);
    }
    if bytes.len() as u64 > limit {
        return Err(Left::Large);
    }
    text_of(bytes)
}

/// The text of a file with these bytes, by the rules of [`read_text`].
pub(super) fn text_of(mut bytes: Vec<u8>) -> Result<String, Left> {
    if is_binary_start(&bytes) {
        return Err(Left::Binary);
    }
    if bytes.starts_with(&[0xff, 0xfe])
        || bytes.starts_with(&[0xfe, 0xff])
        || bytes.starts_with(&[0, 0, 0xfe, 0xff])
    {
        return Err(Left::Encoding);
    }
    if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        bytes.drain(..3);
    }
    if memchr::memchr(0, &bytes).is_some() {
        return Err(Left::Binary);
    }
    String::from_utf8(bytes).map_err(|_| Left::Encoding)
}

/// Whether a file that starts with these bytes is not a text.
pub(super) fn is_binary_start(bytes: &[u8]) -> bool {
    memchr::memchr(0, &bytes[..bytes.len().min(SNIFF)]).is_some()
}

/// Where the last match was, so a file's lines and columns are each
/// measured once: many matches on one long line (minified code) would
/// otherwise each rescan it from its start.
#[derive(Default)]
pub(super) struct Lines {
    /// Byte offset of the last match.
    offset: usize,
    /// Its line, counted from 0.
    line: u64,
    /// Where its line starts and ends.
    line_start: usize,
    line_end: Option<usize>,
    /// Its display column, counted from 0.
    column: u64,
}

/// Describe the match at `range` in `text` as a results row would.
///
/// Returns `None` when `cancel` is set while the column is being measured:
/// the column of a match far along one very long line takes a walk over
/// every character before it, which Quit and Cancel must not wait for.
pub(super) fn hit(
    text: &str,
    range: Range<usize>,
    lines: &mut Lines,
    cancel: &Cancellation,
) -> Option<Hit> {
    let between = &text.as_bytes()[lines.offset..range.start];
    let mut from = lines.offset;
    if let Some(last) = memchr::memrchr(b'\n', between) {
        lines.line += memchr::memchr_iter(b'\n', between).count() as u64;
        lines.line_start = lines.offset + last + 1;
        lines.line_end = None;
        lines.column = 0;
        from = lines.line_start;
    }
    lines.offset = range.start;
    let line_start = lines.line_start;
    let line_end = *lines.line_end.get_or_insert_with(|| {
        text[range.start..]
            .find('\n')
            .map_or(text.len(), |at| range.start + at)
    });
    let line_end = if text[..line_end].ends_with('\r') && line_end > range.end {
        line_end - 1
    } else {
        line_end
    };
    let mut column = lines.column;
    for (index, grapheme) in text[from..range.start].graphemes(true).enumerate() {
        if index % CANCEL_INTERVAL == CANCEL_INTERVAL - 1 && cancel.is_cancelled() {
            return None;
        }
        column += if grapheme == "\t" {
            4 - column % 4
        } else {
            match crate::text::safe(grapheme).width() as u64 {
                0 => 6,
                width => width,
            }
        };
    }
    lines.column = column;
    let preview_start = text.floor_char_boundary(range.start.saturating_sub(24).max(line_start));
    let window_end = text.floor_char_boundary((preview_start + 112).min(text.len()));
    let match_end = text.floor_char_boundary(range.end.min(window_end));
    let preview_end = match_end.max(line_end.min(window_end));
    let display = crate::app::search::display;
    Some(Hit {
        range: range.start as u64..range.end as u64,
        line: lines.line + 1,
        column: column + 1,
        before: format!(
            "{}{}",
            if preview_start > line_start {
                "…"
            } else {
                ""
            },
            display(&text[preview_start..range.start])
        ),
        matched: display(&text[range.start..match_end]),
        after: format!(
            "{}{}",
            display(&text[match_end..preview_end]),
            if preview_end < line_end || match_end < range.end {
                "…"
            } else {
                ""
            }
        ),
        exact: text[range.clone()].into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    fn query(literal: &str) -> Query {
        Query {
            literal: literal.into(),
            match_case: true,
            whole_word: false,
        }
    }

    fn scan(root: &Path, show_hidden: bool, open: Vec<PathBuf>, limits: Limits) -> Progress {
        let mut scan = Scan::start(
            Scope {
                root: root.to_path_buf(),
                show_hidden,
                server: None,
            },
            &query("needle"),
            open,
            limits,
        )
        .unwrap();
        scan.wait();
        let progress = std::mem::take(&mut *lock(&scan.progress));
        assert!(progress.done);
        progress
    }

    fn labels(progress: &Progress) -> Vec<(&str, u64)> {
        progress
            .files
            .iter()
            .map(|file| (file.label.as_ref(), file.count))
            .collect()
    }

    /// S2: tree order, hidden files, `.git`, and each skip reason.
    #[test]
    fn walk_follows_tree_order_and_skips_by_reason() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("b/inner")).unwrap();
        fs::create_dir_all(root.join("A")).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(root.join("sub/.git")).unwrap();
        fs::write(root.join("z.txt"), "needle needle").unwrap();
        fs::write(root.join("b/inner/deep.txt"), "a needle").unwrap();
        fs::write(root.join("b/file.txt"), "needle").unwrap();
        fs::write(root.join("A/x.txt"), "needle").unwrap();
        fs::write(root.join(".hidden"), "needle").unwrap();
        fs::write(root.join(".git/config"), "needle").unwrap();
        fs::write(root.join("sub/.git/HEAD"), "needle").unwrap();
        fs::write(root.join("binary"), b"needle\0").unwrap();
        fs::write(
            root.join("late-nul"),
            [b"needle".repeat(2000), vec![0]].concat(),
        )
        .unwrap();
        fs::write(root.join("latin1"), b"needle \xe9").unwrap();
        fs::write(root.join("utf16"), b"\xff\xfe\x2d\x4e").unwrap();
        fs::write(root.join("big"), "needle".repeat(4)).unwrap();
        fs::write(root.join("bom.txt"), "\u{feff}x needle").unwrap();
        nix::unistd::mkfifo(&root.join("fifo"), nix::sys::stat::Mode::S_IRWXU).unwrap();
        symlink("missing", root.join("broken")).unwrap();
        let limits = Limits {
            size: 16,
            ..Limits::default()
        };
        let progress = scan(root, false, Vec::new(), limits.clone());
        assert_eq!(
            labels(&progress),
            [
                ("A/x.txt", 1),
                ("b/inner/deep.txt", 1),
                ("b/file.txt", 1),
                ("bom.txt", 1),
                ("z.txt", 2)
            ]
        );
        // A BOM is not part of the logical text, as in a tab.
        assert_eq!(progress.files[3].hits[0].range, 2..8);
        assert_eq!(
            progress.skipped,
            Skipped {
                binary: 1,
                large: 2,
                encoding: 2,
                special: 1,
                unreadable: 1,
            }
        );
        assert!(progress.limited.is_none() && progress.error.is_none());
        let lines = progress.skipped.lines();
        assert!(
            lines.contains(&"Skipped 2 files: larger than 16 MiB".to_owned()),
            "{lines:?}"
        );

        let shown = scan(root, true, Vec::new(), limits);
        let shown = labels(&shown);
        assert!(shown.contains(&(".hidden", 1)), "{shown:?}");
        assert!(
            !shown.iter().any(|(label, _)| label.contains(".git")),
            "{shown:?}"
        );
    }

    /// F05: Git metadata stays out of the walk when a link with another
    /// name leads into it, whether the link is to `.git`, a folder inside
    /// it or a file in it. A folder session opened inside `.git` itself
    /// is still searched.
    #[test]
    fn git_metadata_is_skipped_through_links() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join(".git/objects")).unwrap();
        fs::write(root.join(".git/config"), "needle").unwrap();
        fs::write(root.join(".git/objects/pack"), "needle").unwrap();
        fs::write(root.join("plain.txt"), "needle").unwrap();
        symlink(".git", root.join("history")).unwrap();
        symlink(".git/objects", root.join("objs")).unwrap();
        symlink(".git/config", root.join("cfg")).unwrap();
        for hidden in [false, true] {
            let progress = scan(root, hidden, Vec::new(), Limits::default());
            assert_eq!(labels(&progress), [("plain.txt", 1)], "hidden {hidden}");
        }
        let inside = scan(&root.join(".git"), true, Vec::new(), Limits::default());
        assert_eq!(labels(&inside), [("objects/pack", 1), ("config", 1)]);
    }

    /// S2: links are followed out of the folder, loops are skipped, and the
    /// walk stops at its file limit.
    #[test]
    fn links_loops_and_the_file_limit() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("a")).unwrap();
        fs::write(root.join("a/one.txt"), "needle").unwrap();
        symlink(root, root.join("a/up")).unwrap();
        symlink("..", root.join("a/parent")).unwrap();
        fs::write(outside.path().join("out.txt"), "needle").unwrap();
        symlink(outside.path(), root.join("out")).unwrap();
        symlink("a/one.txt", root.join("link.txt")).unwrap();
        let progress = scan(root, true, Vec::new(), Limits::default());
        // A file reached through a second path is searched once, at the
        // first path in tree order.
        assert_eq!(labels(&progress), [("a/one.txt", 1), ("out/out.txt", 1)]);

        fs::remove_file(root.join("link.txt")).unwrap();
        for index in 0..5 {
            fs::write(root.join(format!("f{index}")), "needle").unwrap();
        }
        let limited = scan(
            root,
            true,
            Vec::new(),
            Limits {
                files: 4,
                ..Limits::default()
            },
        );
        assert_eq!(limited.limited, Some(Limit::Walked));
        assert_eq!(limited.examined, 4);
        assert_eq!(limited.files.len(), 4);
    }

    /// S3: files open in tabs are left to the tab search, by path or through a link.
    #[test]
    fn open_files_are_not_searched_twice() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("open.txt"), "needle").unwrap();
        fs::write(root.join("other.txt"), "needle").unwrap();
        symlink("open.txt", root.join("alias.txt")).unwrap();
        let progress = scan(root, true, vec![root.join("open.txt")], Limits::default());
        assert_eq!(labels(&progress), [("other.txt", 1)]);
    }

    /// A missing root reports the side panel's message and searches nothing.
    #[test]
    fn missing_root_is_refused_with_the_panel_message() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("gone");
        let progress = scan(&root, true, Vec::new(), Limits::default());
        assert_eq!(
            progress.error.as_deref(),
            Some(format!("Folder not found: {}", root.display()).as_str())
        );
        assert!(progress.files.is_empty());
    }

    /// Previews, positions and the row budget.
    #[test]
    fn hits_on_one_line_are_measured_incrementally() {
        let text = "a\tb 界 x x\r\nzz x\n\nx 界x";
        let starts: Vec<usize> = text.match_indices('x').map(|(at, _)| at).collect();
        let mut lines = Lines::default();
        for start in starts {
            let range = start..start + 1;
            let cancel = Cancellation::default();
            let incremental = hit(text, range.clone(), &mut lines, &cancel).unwrap();
            let fresh = hit(text, range, &mut Lines::default(), &cancel).unwrap();
            assert_eq!(
                (
                    incremental.line,
                    incremental.column,
                    &incremental.before,
                    &incremental.after
                ),
                (fresh.line, fresh.column, &fresh.before, &fresh.after),
                "match at {start}"
            );
        }
    }

    #[test]
    fn hits_describe_lines_columns_and_previews() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(
            root.join("a.txt"),
            format!("first\r\n\tx needle y\r\n{}needle\n", "-".repeat(40)),
        )
        .unwrap();
        let progress = scan(
            root,
            true,
            Vec::new(),
            Limits {
                rows: 2,
                ..Limits::default()
            },
        );
        let file = &progress.files[0];
        assert_eq!(file.count, 2);
        let first = &file.hits[0];
        assert_eq!((first.line, first.column), (2, 7));
        assert_eq!(
            (
                first.before.as_str(),
                first.matched.as_str(),
                first.after.as_str()
            ),
            ("\\tx ", "needle", " y")
        );
        assert_eq!(&*first.exact, "needle");
        let second = &file.hits[1];
        assert_eq!((second.line, second.column), (3, 41));
        assert!(second.before.starts_with('…'), "{second:?}");
        assert!(!progress.truncated);

        fs::write(root.join("b.txt"), "needle").unwrap();
        let progress = scan(
            root,
            true,
            Vec::new(),
            Limits {
                rows: 2,
                ..Limits::default()
            },
        );
        assert_eq!(progress.files[1].count, 1);
        assert!(progress.files[1].hits.is_empty());
        assert!(progress.truncated);
    }

    /// A `.git` file (the pointer of a linked worktree or a submodule) is
    /// Git metadata like the `.git` folder: it is not searched or listed, so
    /// Replace All cannot rewrite it. Its neighbours are still searched.
    #[test]
    fn git_pointer_files_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("wt/deep")).unwrap();
        fs::write(root.join("wt/.git"), "gitdir: /needle/.git/worktrees/wt\n").unwrap();
        fs::write(
            root.join("wt/deep/.git"),
            "gitdir: /needle/.git/modules/m\n",
        )
        .unwrap();
        fs::write(root.join("wt/a.txt"), "needle").unwrap();
        fs::write(root.join("wt/deep/b.txt"), "needle").unwrap();
        for hidden in [false, true] {
            let progress = scan(root, hidden, Vec::new(), Limits::default());
            assert_eq!(
                labels(&progress),
                [("wt/deep/b.txt", 1), ("wt/a.txt", 1)],
                "hidden {hidden}"
            );
            assert_eq!(progress.examined, 2, "the pointers are not examined");
        }
    }

    /// A folder reached again through links is walked once, at its first
    /// path in tree order, and files reached again do not count towards the
    /// file limit: later files are still searched.
    #[test]
    fn link_duplicates_do_not_use_up_the_file_limit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("a")).unwrap();
        for index in 0..3 {
            fs::write(root.join(format!("a/f{index}")), "needle").unwrap();
        }
        symlink("a", root.join("l1")).unwrap();
        symlink("a", root.join("l2")).unwrap();
        symlink("a/f0", root.join("y-alias")).unwrap();
        fs::write(root.join("z.txt"), "needle").unwrap();
        let progress = scan(
            root,
            true,
            Vec::new(),
            Limits {
                files: 5,
                ..Limits::default()
            },
        );
        assert!(
            progress.limited.is_none(),
            "four distinct files, limit five"
        );
        assert_eq!(
            labels(&progress),
            [("a/f0", 1), ("a/f1", 1), ("a/f2", 1), ("z.txt", 1)]
        );
        assert_eq!(progress.examined, 4);
    }

    /// A folder first reached through a link that sorts before its own name
    /// is listed under the link, as it was before walked folders were
    /// remembered: the first path in tree order wins, later ones are skipped.
    #[test]
    fn a_folder_is_walked_at_its_first_tree_order_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("m/inner")).unwrap();
        fs::write(root.join("m/inner/x.txt"), "needle").unwrap();
        fs::write(root.join("m/y.txt"), "needle").unwrap();
        symlink("m", root.join("b")).unwrap();
        symlink("m/inner", root.join("z")).unwrap();
        let progress = scan(root, true, Vec::new(), Limits::default());
        assert_eq!(labels(&progress), [("b/inner/x.txt", 1), ("b/y.txt", 1)]);
        assert_eq!(progress.examined, 2);
        assert_eq!(progress.skipped, Skipped::default());
    }

    /// Measuring the column of a match far along one very long line stops
    /// when the scan is cancelled, so Quit and Cancel do not wait for it.
    #[test]
    fn column_measurement_stops_when_cancelled() {
        let mut text = "x".repeat(100_000);
        text.push_str("needle");
        let range = 100_000..100_006;
        let cancel = Cancellation::default();
        let measured = hit(&text, range.clone(), &mut Lines::default(), &cancel);
        assert_eq!(
            measured.map(|hit| (hit.line, hit.column)),
            Some((1, 100_001))
        );
        cancel.cancel();
        assert!(
            hit(&text, range, &mut Lines::default(), &cancel).is_none(),
            "the measurement ignored cancellation"
        );
    }

    /// A NUL past the first 8 KiB, in a file within the size limit, makes
    /// it binary: it is skipped like a file a tab could not open, not listed
    /// or counted for Replace All.
    #[test]
    fn a_late_nul_under_the_size_limit_is_binary() {
        let dir = tempfile::tempdir().unwrap();
        let late = [b"needle".repeat(2000), vec![0]].concat();
        assert!(late.len() > SNIFF);
        fs::write(dir.path().join("late"), late).unwrap();
        let progress = scan(dir.path(), false, Vec::new(), Limits::default());
        assert_eq!(labels(&progress), []);
        assert_eq!(
            progress.skipped,
            Skipped {
                binary: 1,
                ..Skipped::default()
            }
        );
    }

    /// Previews of matches longer than the preview window end in `…` while
    /// the exact text is kept whole. Columns count cells as the document
    /// shows them: a control character as `<U+0007>` (eight cells), and a
    /// zero-width character as six.
    #[test]
    fn previews_cut_long_matches_and_measure_hidden_characters() {
        let text = format!("pre {} post", "m".repeat(200));
        let long = hit(
            &text,
            4..204,
            &mut Lines::default(),
            &Cancellation::default(),
        )
        .unwrap();
        assert!(long.after.ends_with('…'), "{long:?}");
        assert!(long.matched.len() < 200, "{long:?}");
        assert_eq!(long.exact.len(), 200);
        assert_eq!((long.line, long.column), (1, 5));
        // A match past the end of its line, longer than the window.
        let text = format!("{}\n{}", "a".repeat(10), "b".repeat(200));
        let across = hit(
            &text,
            0..211,
            &mut Lines::default(),
            &Cancellation::default(),
        )
        .unwrap();
        assert!(across.after.ends_with('…'), "{across:?}");
        assert_eq!(across.exact.len(), 211);

        let text = "\u{7}needle";
        let bell = hit(text, 1..7, &mut Lines::default(), &Cancellation::default()).unwrap();
        assert_eq!((bell.line, bell.column), (1, 9), "{bell:?}");
        let text = "a\u{200b}needle";
        let zero = hit(text, 4..10, &mut Lines::default(), &Cancellation::default()).unwrap();
        assert_eq!(zero.column, 8, "{zero:?}");
    }

    /// Without permission, a folder that cannot be listed and a file that
    /// cannot be opened are counted as unreadable, the rest is still
    /// searched and the scan completes. (A privileged user can read them,
    /// so this runs only without privileges, as in CI.)
    #[test]
    fn unreadable_entries_are_skipped_and_counted() {
        use std::os::unix::fs::PermissionsExt;
        if nix::unistd::geteuid().is_root() {
            return;
        }
        struct Restore(Vec<PathBuf>);
        impl Drop for Restore {
            fn drop(&mut self) {
                for path in &self.0 {
                    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
                }
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("locked")).unwrap();
        fs::write(root.join("locked/inside.txt"), "needle").unwrap();
        fs::write(root.join("secret.txt"), "needle").unwrap();
        fs::write(root.join("open.txt"), "needle").unwrap();
        let _restore = Restore(vec![root.join("locked"), root.join("secret.txt")]);
        fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        fs::set_permissions(root.join("secret.txt"), fs::Permissions::from_mode(0o000)).unwrap();
        let progress = scan(root, false, Vec::new(), Limits::default());
        assert_eq!(labels(&progress), [("open.txt", 1)]);
        assert_eq!(progress.skipped.unreadable, 2, "{:?}", progress.skipped);
        assert!(progress.complete && progress.error.is_none());
        let lines = progress.skipped.lines();
        assert!(
            lines.contains(&"Skipped 2 files: unreadable".to_owned()),
            "{lines:?}"
        );
    }
}
