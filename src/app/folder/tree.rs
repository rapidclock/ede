//! The folder side panel's tree model and its background directory listing.
//!
//! A [`Tree`] holds one [`Listing`] per folder it has asked about, keyed by
//! the folder's path relative to the opened folder (the root is the empty
//! path). Folders are listed only when first expanded, and only their direct
//! children. A [`Lister`] lists folders on a worker thread so the input
//! thread never waits on the file system; its results are applied with
//! [`Tree::apply`].
//!
//! The visible rows are a flattened view of the expanded folders, rebuilt
//! after every change and identified by [`Tree::revision`] so the layout can
//! tell when row positions moved.
//!
//! The folder can also be on a server. Its [`Lister`] is another one then (see
//! [`remote`](super::remote)), and the tree is the same.
//!
//! Symlinks are resolved while listing, at most [`HOP_LIMIT`] links deep, and
//! keep a [`Link`] describing the outcome. A symlinked folder whose target is
//! the root or a folder above it in the displayed path is a loop: it is
//! marked and never expands. Every listing also records its folder's
//! [`Stamp`], which the [`Lister`] compares on a [`Request::Check`] to re-list
//! only folders that changed outside ede.

use super::remote;
use crate::ssh::files::Files;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Component, Components, Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant, SystemTime},
};

/// Entries shown per folder; the rest are summarized in a final row.
pub(crate) const ENTRY_LIMIT: usize = 5_000;
/// The most links followed in one chain (`a → b → c → target`).
pub(crate) const HOP_LIMIT: usize = 3;
/// A folder modified this soon before it was listed may change again within
/// the same timestamp tick, so the next check lists it again regardless.
const SETTLE: Duration = Duration::from_secs(2);
/// A server's clock is less wrong than this.
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// What tells one folder from all others, used to recognize loops.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Identity {
    /// Its device and inode.
    Here(u64, u64),
    /// Its full path on the server, as the server gives it.
    There(PathBuf),
}

/// A listed folder's identity and change marks, read (following links)
/// just before its entries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Stamp {
    pub(crate) identity: Identity,
    modified: (i64, i64),
    changed: (i64, i64),
    /// The folder may have changed since without a sign of it: it was
    /// modified within [`SETTLE`] of being listed.
    unsettled: bool,
    /// When it was listed, for a folder of a server.
    listed: Option<Instant>,
}

impl Stamp {
    /// Read the stamp of `folder` now.
    pub(crate) fn read(folder: &Path) -> io::Result<Self> {
        let metadata = fs::metadata(folder)?;
        let unsettled = metadata
            .modified()
            .ok()
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            // A modification time in the future (clock skew, archives)
            // cannot tell; treat it as settled rather than re-list forever.
            .is_some_and(|age| age < SETTLE);
        Ok(Self {
            identity: Identity::Here(metadata.dev(), metadata.ino()),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            unsettled,
            listed: None,
        })
    }

    /// The stamp of a folder of a server, which was `modified` in this second
    /// of the server's clock and is at `real` there.
    ///
    /// That clock can be wrong, so a change of the last day may be one of this
    /// very second, after which another one leaves no sign. Such a folder is
    /// listed once more, unless `before` is a listing that is [`SETTLE`] old
    /// and had the same time: a second that long ago is over.
    pub(crate) fn of_server(real: PathBuf, modified: Option<u32>, before: Option<&Self>) -> Self {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let now = now.map_or(0, |now| now.as_secs());
        let is_young = modified.is_some_and(|at| now.saturating_sub(at.into()) < DAY.as_secs());
        let mut stamp = Self {
            identity: Identity::There(real),
            modified: (modified.unwrap_or_default().into(), 0),
            changed: (0, 0),
            unsettled: false,
            listed: Some(Instant::now()),
        };
        let is_over = before.is_some_and(|before| {
            let age = before.listed.map(|listed| listed.elapsed());
            before.identity == stamp.identity
                && before.modified == stamp.modified
                && age.is_some_and(|age| age >= SETTLE)
        });
        stamp.unsettled = is_young && !is_over;
        stamp
    }

    /// As if it had been listed this long before.
    #[cfg(test)]
    pub(crate) fn make_older(&mut self, by: Duration) {
        self.listed = self.listed.and_then(|listed| listed.checked_sub(by));
    }

    /// Whether a folder listed with this stamp must be listed again, given
    /// its stamp `now`.
    pub(crate) fn stale(&self, now: &Self) -> bool {
        self.unsettled
            || self.identity != now.identity
            || self.modified != now.modified
            || self.changed != now.changed
    }
}

/// What a directory entry is, following symlinks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Kind {
    Folder,
    File,
    /// A socket, FIFO, device, or a symlink whose target is missing: shown as
    /// a file that cannot be opened.
    Special,
}

/// How a symlink entry resolved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Link {
    /// The chain ends at a file or folder; a folder's identity is kept for
    /// the loop guard, and on a server also where a file really is.
    Resolved(Option<Identity>),
    /// A link in the chain points at nothing; holds the first link's text.
    Broken(String),
    /// More than [`HOP_LIMIT`] links in a row.
    TooMany,
    /// The chain or its target could not be read; holds the reason.
    Unreadable(String),
}

impl Link {
    /// The status line text for a link that cannot be followed.
    pub(crate) fn problem(&self) -> Option<String> {
        match self {
            Self::Resolved(_) => None,
            Self::Broken(target) => Some(format!("Broken link to {}", display_path(target))),
            Self::TooMany => Some("Too many links".into()),
            Self::Unreadable(reason) => Some(format!("Cannot read link target: {reason}")),
        }
    }
}

/// A path's text for display, with control characters replaced.
fn display_path(path: &str) -> String {
    path.chars()
        .map(|c| if c.is_control() { '\u{fffd}' } else { c })
        .collect()
}

/// One child of a listed folder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Entry {
    /// The native file name; display uses a lossy copy.
    pub(crate) name: OsString,
    /// What it is, following links; [`Kind::Special`] for a link that
    /// cannot be followed.
    pub(crate) kind: Kind,
    /// How it resolved, if it is a symlink.
    pub(crate) link: Option<Link>,
}

impl Entry {
    /// Names starting with `.` are hidden when Show hidden files is off.
    fn hidden(&self) -> bool {
        self.name.as_bytes().first() == Some(&b'.')
    }

    /// The resolved folder identity of a symlinked folder.
    fn link_target(&self) -> Option<&Identity> {
        match &self.link {
            Some(Link::Resolved(identity)) => identity.as_ref(),
            _ => None,
        }
    }
}

/// One folder's listing: its entries and its stamp when listed.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Contents {
    pub(crate) entries: Vec<Entry>,
    pub(crate) stamp: Option<Stamp>,
    /// The folder has more entries, which were not read.
    pub(crate) is_cut: bool,
}

impl From<Vec<Entry>> for Contents {
    fn from(entries: Vec<Entry>) -> Self {
        Self {
            entries,
            stamp: None,
            is_cut: false,
        }
    }
}

/// The known state of one folder's children.
#[derive(Clone, Debug)]
enum Listing {
    Loading,
    Loaded(Contents),
    Failed(String),
}

/// How an entry row is marked beyond its kind.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Mark {
    /// An ordinary entry.
    Plain,
    /// A symlink that resolves: italic name and a dim `→`.
    Link,
    /// A symlink that cannot be followed: red indicator; the text is the
    /// reason shown in the status line when it is selected.
    Problem(String),
    /// A symlinked folder that leads back to the root or an ancestor: dim
    /// `loop`, never expanded.
    Loop,
}

/// What one visible row shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RowKind {
    /// A file or folder at `path` (relative to the root).
    Entry {
        path: PathBuf,
        kind: Kind,
        expanded: bool,
        mark: Mark,
    },
    /// The dim `loading…` child of a folder being listed.
    Loading,
    /// The same for a folder that waits for the connection to its server.
    Waiting(String),
    /// The dim error child of a folder that cannot be listed.
    Error(String),
    /// The dim `… N more not shown` child of a large folder.
    More(usize),
    /// The same for a folder so large that ede did not read all of it.
    AtLeast(usize),
    /// The temporary row of New File or New Folder, holding the name field.
    Draft(Kind),
    /// The red validation or file-system error under a name field.
    DraftError(String),
}

/// One visible row: its depth below the root (root children are 0) and kind.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Row {
    pub(crate) depth: usize,
    pub(crate) kind: RowKind,
}

impl Row {
    /// The entry path of an entry row.
    pub(crate) fn path(&self) -> Option<&Path> {
        match &self.kind {
            RowKind::Entry { path, .. } => Some(path),
            _ => None,
        }
    }

    /// The display name: the final component with invalid UTF-8 replaced by
    /// `�` and control characters by `�`, or the message of a dim row.
    pub(crate) fn label(&self) -> String {
        match &self.kind {
            RowKind::Entry { path, .. } => display_name(path.file_name().unwrap_or_default()),
            RowKind::Loading => "loading…".into(),
            RowKind::Error(message) | RowKind::Waiting(message) => message.clone(),
            RowKind::More(count) => format!("… {count} more not shown"),
            RowKind::AtLeast(count) => format!("… {count} or more not shown"),
            RowKind::Draft(_) => String::new(),
            RowKind::DraftError(message) => message.clone(),
        }
    }
}

/// A user-visible name: lossy UTF-8 with control characters replaced.
pub(crate) fn display_name(name: &OsStr) -> String {
    name.to_string_lossy()
        .chars()
        .map(|c| if c.is_control() { '\u{fffd}' } else { c })
        .collect()
}

/// Where the inline name field is, so its rows can be placed in the tree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Draft {
    /// New File or New Folder: a temporary row at the top of `folder`'s
    /// children (root-relative).
    New { folder: PathBuf, kind: Kind },
    /// Rename: the field replaces the name of the row for `path`.
    Rename(PathBuf),
}

/// The expandable model of one opened folder.
pub(crate) struct Tree {
    listings: HashMap<PathBuf, Listing>,
    expanded: BTreeSet<PathBuf>,
    /// Expanded folders restored from saved state whose listing has not
    /// arrived yet. If one turns out to be missing, it is dropped silently.
    restoring: HashSet<PathBuf>,
    show_hidden: bool,
    /// Hidden entries shown anyway because they were just created or renamed
    /// here; forgotten when their folder is collapsed.
    revealed: HashSet<PathBuf>,
    /// The inline name field's place and its error, if one is open.
    draft: Option<(Draft, Option<String>)>,
    rows: Vec<Row>,
    revision: u64,
    /// Parents to list again (see [`Tree::take_relists`]).
    relist: Vec<PathBuf>,
    /// An entry whose inline rename is with the editor: a listing that
    /// already lacks it keeps its expanded state for [`Tree::renamed`].
    renaming: Option<PathBuf>,
    /// What stands in a folder that has no listing, while its server is not
    /// connected.
    waiting: Option<String>,
}

impl Tree {
    /// A tree whose root and the `expanded` folders are expanded. The caller
    /// requests the listings returned by [`Tree::wanted`].
    pub(crate) fn new(expanded: &[PathBuf], show_hidden: bool) -> Self {
        let expanded: BTreeSet<PathBuf> = expanded.iter().cloned().collect();
        let mut tree = Self {
            listings: HashMap::new(),
            restoring: expanded.iter().cloned().collect(),
            expanded,
            show_hidden,
            revealed: HashSet::new(),
            draft: None,
            rows: Vec::new(),
            revision: 0,
            relist: Vec::new(),
            renaming: None,
            waiting: None,
        };
        tree.rebuild();
        tree
    }

    /// Mark `path` (root-relative) as being renamed until the answer
    /// arrives, or clear the mark.
    pub(crate) fn set_renaming(&mut self, path: Option<PathBuf>) {
        self.renaming = path;
    }

    /// Set or clear what stands in a folder that has no listing while its
    /// server is not connected.
    pub(crate) fn set_waiting(&mut self, waiting: Option<String>) {
        if self.waiting != waiting {
            self.waiting = waiting;
            self.rebuild();
        }
    }

    /// The answers to all that was asked for will not come. A folder that is
    /// expanded can be [asked](Self::asked) for again. One that the user has
    /// collapsed since would wait for ever, also when it is expanded later.
    pub(crate) fn forget_unanswered(&mut self) {
        let expanded = &self.expanded;
        self.listings.retain(|folder, listing| {
            let is_kept = folder.as_os_str().is_empty() || expanded.contains(folder);
            is_kept || !matches!(listing, Listing::Loading)
        });
    }

    /// Folders to list again because a listed child vanished, for the
    /// caller to request.
    pub(crate) fn take_relists(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.relist)
    }

    /// Folders that are expanded and visible but have no listing yet, root
    /// first. Each is marked loading; list it and pass the result to
    /// [`Tree::apply`].
    pub(crate) fn wanted(&mut self) -> Vec<PathBuf> {
        let mut wanted = Vec::new();
        self.collect_wanted(PathBuf::new(), &mut Vec::new(), &mut wanted);
        for path in &wanted {
            self.listings.insert(path.clone(), Listing::Loading);
        }
        if !wanted.is_empty() {
            self.rebuild();
        }
        wanted
    }

    fn collect_wanted(
        &self,
        folder: PathBuf,
        ancestors: &mut Vec<Identity>,
        wanted: &mut Vec<PathBuf>,
    ) {
        match self.listings.get(&folder) {
            None => wanted.push(folder),
            Some(Listing::Loaded(contents)) => {
                let pushed = push_identity(ancestors, contents);
                for entry in &contents.entries {
                    let path = folder.join(&entry.name);
                    if entry.kind == Kind::Folder
                        && self.expanded.contains(&path)
                        && self.visible(entry, &path)
                        && !looped(entry, ancestors)
                    {
                        self.collect_wanted(path, ancestors, wanted);
                    }
                }
                if pushed {
                    ancestors.pop();
                }
            }
            Some(_) => {}
        }
    }

    /// Install a listing for `folder` without a stamp (tests and callers
    /// that build entries in memory).
    #[cfg(test)]
    pub(crate) fn apply(&mut self, folder: PathBuf, result: Result<Vec<Entry>, String>) -> bool {
        self.apply_listing(folder, result.map(Contents::from))
    }

    /// Install a listing for `folder`, as first listed or listed again, and
    /// rebuild the rows: [`Tree::install`] followed by [`Tree::rebuild`].
    ///
    /// Returns whether the expanded set changed.
    pub(crate) fn apply_listing(
        &mut self,
        folder: PathBuf,
        result: Result<Contents, String>,
    ) -> bool {
        let changed = self.install(folder, result);
        self.rebuild();
        changed
    }

    /// Record a listing for `folder` without rebuilding the rows. Several
    /// listings that arrive together are installed one after another and
    /// followed by a single [`Tree::rebuild`], so a batch costs one pass
    /// over the rows instead of one per listing. Until then
    /// [`Tree::rows`] still shows the tree as it was.
    ///
    /// Expanded children that are no longer folders here are forgotten with
    /// everything below them. A restored folder that no longer exists is
    /// forgotten; one listed before that vanished keeps its rows and its
    /// parent is queued to be listed again ([`Tree::take_relists`]); one
    /// the user expanded for the first time shows the error. If the root
    /// cannot be listed, every listing is dropped and the expanded folders
    /// are kept to be restored when it lists again.
    ///
    /// A listing for a folder the tree holds nothing for is ignored: it was
    /// asked for before the folder was deleted, forgotten or renamed (see
    /// [`Tree::renamed`]), and keeping it would show stale contents under a
    /// later folder of the same name.
    ///
    /// Returns whether the expanded set changed.
    pub(crate) fn install(&mut self, folder: PathBuf, result: Result<Contents, String>) -> bool {
        // While the root fails, listings below it (asked for before it
        // failed) are stale and must not prune the saved expanded set.
        if !folder.as_os_str().is_empty()
            && (self.root_error().is_some() || !self.listings.contains_key(&folder))
        {
            return false;
        }
        let restored = self.restoring.remove(&folder);
        let before = self.expanded.len();
        let listing = match result {
            Ok(contents) => {
                let gone: Vec<PathBuf> = self
                    .expanded
                    .iter()
                    .filter(|path| {
                        path.parent() == Some(folder.as_path())
                            && !contents.is_cut
                            && self.renaming.as_deref() != Some(path.as_path())
                            && !contents.entries.iter().any(|entry| {
                                entry.kind == Kind::Folder
                                    && Some(entry.name.as_os_str()) == path.file_name()
                            })
                    })
                    .cloned()
                    .collect();
                for path in gone {
                    self.forget(&path);
                }
                Listing::Loaded(contents)
            }
            Err(message) if folder.as_os_str().is_empty() => {
                self.listings.clear();
                self.restoring = self.expanded.iter().cloned().collect();
                Listing::Failed(message)
            }
            // A restored folder that no longer exists is forgotten; its row
            // goes when its parent is listed.
            Err(message) if restored && message == NOT_FOUND => {
                self.forget(&folder);
                return self.expanded.len() != before;
            }
            // A folder shown before that vanished keeps its rows until its
            // parent is listed again, which removes it; if the root went
            // with it, the root's failure keeps the expanded set instead.
            Err(message)
                if message == NOT_FOUND
                    && matches!(self.listings.get(&folder), Some(Listing::Loaded(_))) =>
            {
                let parent = folder.parent().unwrap_or(Path::new("")).to_path_buf();
                if !self.relist.contains(&parent) {
                    self.relist.push(parent);
                }
                return false;
            }
            Err(message) => Listing::Failed(message),
        };
        self.listings.insert(folder, listing);
        self.expanded.len() != before
    }

    /// Drop the expanded state, listings and revealed state of `path` and
    /// everything below it.
    fn forget(&mut self, path: &Path) {
        self.expanded.retain(|folder| !folder.starts_with(path));
        self.restoring.retain(|folder| !folder.starts_with(path));
        self.revealed.retain(|entry| !entry.starts_with(path));
        self.listings.retain(|folder, _| !folder.starts_with(path));
    }

    /// The root's listing error, while the root cannot be listed.
    pub(crate) fn root_error(&self) -> Option<&str> {
        match self.listings.get(Path::new("")) {
            Some(Listing::Failed(message)) => Some(message),
            _ => None,
        }
    }

    /// Whether `folder`'s last listing failed.
    pub(crate) fn failed(&self, folder: &Path) -> bool {
        matches!(self.listings.get(folder), Some(Listing::Failed(_)))
    }

    /// The stamp of `folder`'s finished listing, if it has one.
    pub(crate) fn stamp(&self, folder: &Path) -> Option<&Stamp> {
        match self.listings.get(folder) {
            Some(Listing::Loaded(contents)) => contents.stamp.as_ref(),
            _ => None,
        }
    }

    /// Where the entry at `path` (root-relative) really is on its server, as
    /// far as the listings tell. A link is not followed for `itself`.
    pub(crate) fn real_path(&self, path: &Path, itself: bool) -> Option<PathBuf> {
        let there = |identity: &Identity| match identity {
            Identity::There(real) => Some(real.clone()),
            Identity::Here(..) => None,
        };
        let Some(name) = path.file_name() else {
            return there(&self.stamp(Path::new(""))?.identity);
        };
        let parent = path.parent().unwrap_or(Path::new(""));
        let link = match self.listings.get(parent) {
            Some(Listing::Loaded(contents)) if !itself => {
                let mut entries = contents.entries.iter();
                entries
                    .find(|entry| entry.name == name)
                    .and_then(|entry| entry.link.as_ref())
            }
            _ => None,
        };
        match link {
            Some(Link::Resolved(real)) => there(real.as_ref()?),
            Some(_) => None,
            None => Some(self.real_path(parent, false)?.join(name)),
        }
    }

    /// The symlink entries of a listed `folder` whose names `keep` accepts,
    /// with how each resolved, for a [`Check`].
    pub(crate) fn links(
        &self,
        folder: &Path,
        keep: impl Fn(&OsStr) -> bool,
    ) -> Vec<(OsString, Kind, Link)> {
        match self.listings.get(folder) {
            Some(Listing::Loaded(contents)) => contents
                .entries
                .iter()
                .filter(|entry| entry.link.is_some() && keep(&entry.name))
                .filter_map(|entry| {
                    let link = entry.link.clone()?;
                    Some((entry.name.clone(), entry.kind, link))
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Folders Refresh lists again: the root and every expanded folder that
    /// has been listed or failed, parents first.
    pub(crate) fn refreshable(&self) -> Vec<PathBuf> {
        self.known(|listing| !matches!(listing, Listing::Loading))
    }

    /// Those, and the ones that were asked for and have no listing yet.
    pub(crate) fn asked(&self) -> Vec<PathBuf> {
        self.known(|_| true)
    }

    /// The root and the expanded folders with such a listing, parents first.
    fn known(&self, is_wanted: impl Fn(&Listing) -> bool) -> Vec<PathBuf> {
        let mut folders: Vec<PathBuf> = std::iter::once(PathBuf::new())
            .chain(self.expanded.iter().cloned())
            .filter(|folder| self.listings.get(folder).is_some_and(&is_wanted))
            .collect();
        folders.sort_by_key(|folder| folder.components().count());
        folders
    }

    /// The folder whose children include row `index`: the parent of an
    /// entry, or the folder above a `loading…`, error or name field row.
    pub(crate) fn row_folder(&self, index: usize) -> Option<PathBuf> {
        let row = self.rows.get(index)?;
        if let Some(path) = row.path() {
            return Some(path.parent().unwrap_or(Path::new("")).to_path_buf());
        }
        Some(
            self.rows[..index]
                .iter()
                .rev()
                .find(|above| above.depth < row.depth)
                .and_then(Row::path)
                .map_or_else(PathBuf::new, Path::to_path_buf),
        )
    }

    /// Whether `folder` is expanded.
    pub(crate) fn is_expanded(&self, folder: &Path) -> bool {
        folder.as_os_str().is_empty() || self.expanded.contains(folder)
    }

    /// Whether `path` (root-relative) and the folders above it are still
    /// in their parents' listings, as a folder when `folder` is set. A
    /// folder being listed or failing counts as present; one forgotten
    /// because a folder above it vanished does not. The root always is.
    pub(crate) fn has_entry(&self, path: &Path, folder: bool) -> bool {
        let Some(name) = path.file_name() else {
            return true;
        };
        let parent = path.parent().unwrap_or(Path::new(""));
        if !self.has_entry(parent, true) {
            return false;
        }
        match self.listings.get(parent) {
            Some(Listing::Loaded(contents)) => contents
                .entries
                .iter()
                .any(|entry| entry.name == name && (!folder || entry.kind == Kind::Folder)),
            Some(Listing::Loading | Listing::Failed(_)) => true,
            None => false,
        }
    }

    /// The visible rows, root children first.
    pub(crate) fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// Changes whenever the rows change.
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    /// Show or hide names starting with `.` at every level.
    pub(crate) fn set_show_hidden(&mut self, show: bool) {
        if self.show_hidden != show {
            self.show_hidden = show;
            self.rebuild();
        }
    }

    /// Expanded folders, root-relative and sorted, for saving.
    pub(crate) fn expanded(&self) -> Vec<PathBuf> {
        self.expanded.iter().cloned().collect()
    }

    /// Expand or collapse `folder`. Returns whether anything changed.
    pub(crate) fn set_expanded(&mut self, folder: &Path, expand: bool) -> bool {
        if expand
            && self.index_of(folder).is_some_and(|index| {
                matches!(
                    &self.rows[index].kind,
                    RowKind::Entry {
                        mark: Mark::Loop,
                        ..
                    }
                )
            })
        {
            return false;
        }
        let changed = if expand {
            self.expanded.insert(folder.to_path_buf())
        } else {
            self.expanded.remove(folder)
        };
        if changed {
            self.restoring.remove(folder);
            if !expand {
                self.revealed.retain(|path| path.parent() != Some(folder));
            }
            if expand {
                // A folder that failed before is listed again on expand.
                if matches!(self.listings.get(folder), Some(Listing::Failed(_))) {
                    self.listings.remove(folder);
                }
            }
            self.rebuild();
        }
        changed
    }

    /// The index of the row showing `path`, if it is visible.
    pub(crate) fn index_of(&self, path: &Path) -> Option<usize> {
        self.rows.iter().position(|row| row.path() == Some(path))
    }

    /// Open, move or close the inline name field, with its current error.
    pub(crate) fn set_draft(&mut self, draft: Option<(Draft, Option<String>)>) {
        if self.draft != draft {
            self.draft = draft;
            self.rebuild();
            // A rename keeps the rows but adds the name field's target, so
            // the layout must be rebuilt even when no row changed.
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// The index of the row holding the name field, if it is visible.
    pub(crate) fn draft_index(&self) -> Option<usize> {
        match &self.draft.as_ref()?.0 {
            Draft::New { .. } => self
                .rows
                .iter()
                .position(|row| matches!(row.kind, RowKind::Draft(_))),
            Draft::Rename(path) => self.index_of(path),
        }
    }

    /// Show `path` even if it is hidden, until its folder is collapsed.
    pub(crate) fn reveal(&mut self, path: &Path) {
        if self.revealed.insert(path.to_path_buf()) {
            self.rebuild();
        }
    }

    /// Whether `folder` has a finished listing, so it can be listed again
    /// without first showing `loading…`.
    pub(crate) fn listed(&self, folder: &Path) -> bool {
        matches!(self.listings.get(folder), Some(Listing::Loaded(_)))
    }

    /// Forget the deleted entry at `path` (root-relative): its row, and the
    /// expanded state, listings and revealed state of everything inside it.
    pub(crate) fn removed(&mut self, path: &Path) {
        self.forget(path);
        let parent = path.parent().unwrap_or(Path::new(""));
        if let Some(name) = path.file_name()
            && let Some(Listing::Loaded(contents)) = self.listings.get_mut(parent)
        {
            contents.entries.retain(|entry| entry.name != name);
        }
        self.rebuild();
    }

    /// The entry to select once the entry at `path` is gone: the next
    /// sibling, else the previous one, else the parent (`None` for the root).
    pub(crate) fn after_removal(&self, path: &Path) -> Option<PathBuf> {
        let parent = path.parent().unwrap_or(Path::new(""));
        let index = self.index_of(path)?;
        let next = self.rows[index + 1..]
            .iter()
            .filter_map(|row| row.path())
            .find(|p| !p.starts_with(path))
            .filter(|p| p.parent() == Some(parent));
        let previous = self.rows[..index]
            .iter()
            .rev()
            .filter_map(Row::path)
            .find(|p| p.parent() == Some(parent));
        next.or(previous)
            .map(Path::to_path_buf)
            .or_else(|| (!parent.as_os_str().is_empty()).then(|| parent.to_path_buf()))
    }

    /// Follow a rename of the entry at `from` to `to` (root-relative): its
    /// name in the parent's listing, its expanded state, listings and
    /// revealed state move with it, so nothing collapses or flickers.
    ///
    /// A folder at or below `from` that is still being listed was asked for
    /// under its old name, and the answer to that request is ignored (see
    /// [`Tree::install`]). Such a folder is left without a listing so that
    /// [`Tree::wanted`] asks for it again under its new name; the caller
    /// requests what it returns.
    pub(crate) fn renamed(&mut self, from: &Path, to: &Path) {
        let rebase = |path: &PathBuf| rebased(path, from, to);
        let move_set = |set: &mut BTreeSet<PathBuf>| {
            *set = set
                .iter()
                .map(|path| rebase(path).unwrap_or_else(|| path.clone()))
                .collect();
        };
        move_set(&mut self.expanded);
        self.restoring = self
            .restoring
            .iter()
            .map(|path| rebase(path).unwrap_or_else(|| path.clone()))
            .collect();
        self.revealed = self
            .revealed
            .iter()
            .map(|path| rebase(path).unwrap_or_else(|| path.clone()))
            .collect();
        self.listings = std::mem::take(&mut self.listings)
            .into_iter()
            // Nothing was at the new name: a listing kept from an earlier
            // folder there is stale and must not replace the one moving in.
            .filter(|(path, listing)| {
                !path.starts_with(to)
                    && !(matches!(listing, Listing::Loading) && path.starts_with(from))
            })
            .map(|(path, listing)| (rebase(&path).unwrap_or(path), listing))
            .collect();
        let parent = from.parent().unwrap_or(Path::new(""));
        if let (Some(old), Some(new)) = (from.file_name(), to.file_name())
            && let Some(Listing::Loaded(contents)) = self.listings.get_mut(parent)
            && let Some(entry) = contents.entries.iter_mut().find(|entry| entry.name == old)
        {
            entry.name = new.to_os_string();
            sort(&mut contents.entries);
        }
        self.rebuild();
    }

    /// Flatten the expanded folders into the visible rows again, after a
    /// change to the listings, the expanded set or the name field. The
    /// revision moves only if a row changed.
    pub(crate) fn rebuild(&mut self) {
        let mut rows = Vec::new();
        self.flatten(Path::new(""), 0, &mut Vec::new(), &mut rows);
        if rows != self.rows {
            self.rows = rows;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Whether `entry` at `path` is shown under the hidden-files option.
    fn visible(&self, entry: &Entry, path: &Path) -> bool {
        self.show_hidden || !entry.hidden() || self.revealed.contains(path)
    }

    /// Push the error row under the name field, if there is an error.
    fn push_draft_error(&self, depth: usize, rows: &mut Vec<Row>) {
        if let Some((_, Some(error))) = &self.draft {
            rows.push(Row {
                depth,
                kind: RowKind::DraftError(error.clone()),
            });
        }
    }

    fn flatten(
        &self,
        folder: &Path,
        depth: usize,
        ancestors: &mut Vec<Identity>,
        rows: &mut Vec<Row>,
    ) {
        if let Some((
            Draft::New {
                folder: target,
                kind,
            },
            _,
        )) = &self.draft
            && target == folder
        {
            rows.push(Row {
                depth,
                kind: RowKind::Draft(*kind),
            });
            self.push_draft_error(depth, rows);
        }
        match self.listings.get(folder) {
            None | Some(Listing::Loading) => rows.push(Row {
                depth,
                kind: match &self.waiting {
                    Some(waiting) => RowKind::Waiting(waiting.clone()),
                    None => RowKind::Loading,
                },
            }),
            Some(Listing::Failed(message)) => rows.push(Row {
                depth,
                kind: RowKind::Error(message.clone()),
            }),
            Some(Listing::Loaded(contents)) => {
                let pushed = push_identity(ancestors, contents);
                let mut shown = 0;
                let mut more = 0;
                for entry in contents
                    .entries
                    .iter()
                    // The joined path is only needed for a hidden name.
                    .filter(|entry| {
                        self.show_hidden
                            || !entry.hidden()
                            || self.revealed.contains(&folder.join(&entry.name))
                    })
                {
                    if shown == ENTRY_LIMIT {
                        more += 1;
                        continue;
                    }
                    shown += 1;
                    let path = folder.join(&entry.name);
                    let mark = match &entry.link {
                        None => Mark::Plain,
                        Some(_) if looped(entry, ancestors) => Mark::Loop,
                        Some(link) => link.problem().map_or(Mark::Link, Mark::Problem),
                    };
                    let expanded = entry.kind == Kind::Folder
                        && mark != Mark::Loop
                        && self.expanded.contains(&path);
                    rows.push(Row {
                        depth,
                        kind: RowKind::Entry {
                            path: path.clone(),
                            kind: entry.kind,
                            expanded,
                            mark,
                        },
                    });
                    if matches!(&self.draft, Some((Draft::Rename(renamed), _)) if *renamed == path)
                    {
                        self.push_draft_error(depth, rows);
                    }
                    if expanded {
                        self.flatten(&path, depth + 1, ancestors, rows);
                    }
                }
                if more > 0 || contents.is_cut {
                    rows.push(Row {
                        depth,
                        kind: if contents.is_cut {
                            // One at least, which was seen and not taken.
                            RowKind::AtLeast(more.max(1))
                        } else {
                            RowKind::More(more)
                        },
                    });
                }
                if pushed {
                    ancestors.pop();
                }
            }
        }
    }
}

/// Push a listed folder's identity onto the displayed path. Returns
/// whether one was pushed (listings built in memory have none).
fn push_identity(ancestors: &mut Vec<Identity>, contents: &Contents) -> bool {
    contents
        .stamp
        .as_ref()
        .map(|stamp| ancestors.push(stamp.identity.clone()))
        .is_some()
}

/// Whether `entry` is a symlinked folder leading back to the root or a
/// folder above it in the displayed path. The paths of a server also tell
/// whether it leads to a folder that holds the root.
fn looped(entry: &Entry, ancestors: &[Identity]) -> bool {
    let holds_root = |target: &Identity| match (target, ancestors.first()) {
        (Identity::There(target), Some(Identity::There(root))) => root.starts_with(target),
        _ => false,
    };
    entry
        .link_target()
        .is_some_and(|target| ancestors.contains(target) || holds_root(target))
}

/// The error text of a folder that no longer exists.
pub(crate) const NOT_FOUND: &str = "Folder not found";

/// A short, user-facing reason a folder cannot be listed.
fn reason(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => NOT_FOUND.into(),
        io::ErrorKind::PermissionDenied => "Permission denied".into(),
        io::ErrorKind::NotADirectory => "Not a folder".into(),
        _ => error.to_string(),
    }
}

/// A short, user-facing reason a link target cannot be read.
fn link_reason(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::PermissionDenied => "Permission denied".into(),
        _ => error.to_string(),
    }
}

/// Follow the symlink at `path` and classify what it leads to.
///
/// The target is walked one component at a time, as the kernel would,
/// counting every symlink met: the link itself, each link in a chain, and
/// links in the target's folder components (`a → p1/file` where `p1` is a
/// link). More than [`HOP_LIMIT`] in all is [`Link::TooMany`]. The folder
/// holding `path` is taken as resolved (its own links were followed by
/// whoever listed it) and does not count. `..` steps out of the physical
/// folder reached so far, which is what the kernel does after a link.
pub(crate) fn resolve(path: &Path) -> (Kind, Link) {
    let first = match fs::read_link(path) {
        Ok(target) => target,
        Err(error) => return (Kind::Special, Link::Unreadable(link_reason(&error))),
    };
    let broken = || {
        (
            Kind::Special,
            Link::Broken(first.to_string_lossy().into_owned()),
        )
    };
    let mut base = match fs::canonicalize(path.parent().unwrap_or(Path::new("/"))) {
        Ok(base) => base,
        Err(error) => return (Kind::Special, Link::Unreadable(link_reason(&error))),
    };
    let mut hops = 1;
    // Components still to walk, last first.
    let mut pending: Vec<OsString> = Vec::new();
    push_components(&first, &mut pending);
    let mut last = None;
    while let Some(component) = pending.pop() {
        if component == "/" {
            base = PathBuf::from("/");
            last = None;
            continue;
        }
        if component == ".." {
            base.pop();
            last = None;
            continue;
        }
        let next = base.join(&component);
        match fs::symlink_metadata(&next) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return broken(),
            Err(error) => return (Kind::Special, Link::Unreadable(link_reason(&error))),
            Ok(metadata) if metadata.file_type().is_symlink() => {
                hops += 1;
                if hops > HOP_LIMIT {
                    return (Kind::Special, Link::TooMany);
                }
                match fs::read_link(&next) {
                    Ok(target) => push_components(&target, &mut pending),
                    Err(error) => {
                        return (Kind::Special, Link::Unreadable(link_reason(&error)));
                    }
                }
            }
            Ok(metadata) => {
                if !pending.is_empty() && !metadata.is_dir() {
                    // `file/more`: the kernel reports "Not a directory".
                    let error = io::Error::from(io::ErrorKind::NotADirectory);
                    return (Kind::Special, Link::Unreadable(link_reason(&error)));
                }
                base = next;
                last = Some(metadata);
            }
        }
    }
    // The walk ended on a folder named by `/`, `..` or a link to one: read
    // it, since no component's metadata describes it.
    let metadata = match last {
        Some(metadata) => metadata,
        None => match fs::symlink_metadata(&base) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return broken(),
            Err(error) => return (Kind::Special, Link::Unreadable(link_reason(&error))),
        },
    };
    if metadata.is_dir() {
        (
            Kind::Folder,
            Link::Resolved(Some(Identity::Here(metadata.dev(), metadata.ino()))),
        )
    } else if metadata.is_file() {
        (Kind::File, Link::Resolved(None))
    } else {
        (Kind::Special, Link::Resolved(None))
    }
}

/// Push the components of a link `target` onto `pending` so they pop in
/// order: an absolute target starts with `/`; `.` is dropped.
fn push_components(target: &Path, pending: &mut Vec<OsString>) {
    use std::path::Component;
    let parts: Vec<OsString> = target
        .components()
        .filter_map(|component| match component {
            Component::RootDir | Component::Prefix(_) => Some("/".into()),
            Component::CurDir => None,
            Component::ParentDir => Some("..".into()),
            Component::Normal(name) => Some(name.to_os_string()),
        })
        .collect();
    pending.extend(parts.into_iter().rev());
}

/// List the direct children of `folder`, sorted for display: folders, then
/// everything else, each by name ignoring case with a byte comparison as
/// the tie break. Symlinks are classified by what they point to, following
/// at most [`HOP_LIMIT`] links.
#[cfg(test)]
pub(crate) fn list(folder: &Path) -> Result<Vec<Entry>, String> {
    list_contents(folder).map(|contents| contents.entries)
}

/// [`list`] with the folder's [`Stamp`], read before the entries so a change
/// made while listing is seen by the next check.
pub(crate) fn list_contents(folder: &Path) -> Result<Contents, String> {
    let stamp = Stamp::read(folder).map_err(|error| reason(&error))?;
    let mut entries = Vec::new();
    for entry in fs::read_dir(folder).map_err(|error| reason(&error))? {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        let symlink = entry.file_type().is_ok_and(|kind| kind.is_symlink());
        let (kind, link) = if symlink {
            let (kind, link) = resolve(&path);
            (kind, Some(link))
        } else {
            let kind = match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_dir() => Kind::Folder,
                Ok(metadata) if metadata.is_file() => Kind::File,
                _ => Kind::Special,
            };
            (kind, None)
        };
        entries.push(Entry {
            name: entry.file_name(),
            kind,
            link,
        });
    }
    sort(&mut entries);
    Ok(Contents {
        entries,
        stamp: Some(stamp),
        is_cut: false,
    })
}

/// Where `path` is after `from` got the name `to`. `None` when it is not
/// `from` and not in it.
pub(super) fn rebased(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(from).ok()?;
    Some(match rest.as_os_str().is_empty() {
        true => to.to_path_buf(),
        false => to.join(rest),
    })
}

/// Folders first, then by lowercase name, then by native bytes.
pub(super) fn sort(entries: &mut [Entry]) {
    entries.sort_by_cached_key(|entry| sort_key(entry.kind == Kind::Folder, &entry.name));
}

/// What the entries of a folder are sorted by.
pub(crate) fn sort_key(is_folder: bool, name: &OsStr) -> (bool, String, Vec<u8>) {
    let shown = name.to_string_lossy().to_lowercase();
    (!is_folder, shown, name.as_bytes().to_vec())
}

/// Which of two files a walk of the tree comes to first, by their paths in it.
pub(crate) fn walk_order(one: &Path, other: &Path) -> std::cmp::Ordering {
    let (mut one, mut other) = (one.components(), other.components());
    loop {
        let (Some(name), Some(other_name)) = (one.next(), other.next()) else {
            return one.as_path().cmp(other.as_path());
        };
        if name != other_name {
            let key =
                |name: Component, rest: Components| sort_key(rest.count() != 0, name.as_os_str());
            return key(name, one).cmp(&key(other_name, other));
        }
    }
}

/// Work for the [`Lister`]'s worker.
#[derive(Clone, Debug)]
pub(crate) enum Request {
    /// List this folder (root-relative).
    List(PathBuf),
    /// Read each folder's stamp and list those that changed since the
    /// given stamp, or that can no longer be read; a folder without a stamp
    /// (its last listing failed) is listed again, and so is one where a
    /// listed link now resolves differently. Ends with [`Reply::Checked`].
    Check(Vec<Check>),
    /// Wait at the barrier before taking the next request (see
    /// [`Lister::pause`]).
    #[cfg(test)]
    Pause(std::sync::Arc<std::sync::Barrier>),
}

/// One folder of a [`Request::Check`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Check {
    /// The folder, root-relative.
    pub(crate) folder: PathBuf,
    /// Its stamp when last listed; `None` when that listing failed.
    pub(crate) stamp: Option<Stamp>,
    /// Links in it (name, kind, how they resolved when listed) to resolve
    /// again. A link's target can change without touching the folder that
    /// holds the link, so its stamp alone misses a repaired or broken link.
    pub(crate) links: Vec<(OsString, Kind, Link)>,
}

/// What the [`Lister`]'s worker sends back.
#[derive(Clone, Debug)]
pub(crate) enum Reply {
    /// A finished listing: the number of the request it answers (see
    /// [`Lister::sent`]), the folder (root-relative) and its contents or
    /// error.
    Listed(u64, PathBuf, Result<Contents, String>),
    /// A [`Request::Check`] is complete; its listings came before this.
    Checked,
}

/// Lists folders of one root on a worker thread, in request order.
///
/// Requests are numbered from 1 in the order they are sent, and every
/// listing says which request it answers. A caller that changes a folder
/// itself notes [`Lister::sent`] at that moment: a listing numbered at or
/// below it was asked for earlier and may have been read before the change.
///
/// Dropping the lister stops the worker after its current request.
///
/// The folders of a server are listed by several workers, so their answers can
/// come in another order. As long as there is no connection nothing is sent,
/// and what a connection cut off gets no answer: the caller asks for all of it
/// again when [`Lister::connect`] says that there is a new one.
pub(crate) struct Lister {
    worker: Worker,
    results: Receiver<Reply>,
    /// The number of the last request sent.
    sent: std::cell::Cell<u64>,
}

/// Who does the work of a [`Lister`].
enum Worker {
    Here(Sender<(u64, Request)>),
    There(remote::Workers, Option<Files>),
}

impl Lister {
    /// Start a worker for folders under `root`.
    pub(crate) fn new(root: PathBuf) -> Self {
        let (requests, inbox) = mpsc::channel::<(u64, Request)>();
        let (outbox, results) = mpsc::channel();
        // Without a worker, every listing reports the failure: its end of the
        // channel is dropped with it.
        let _ = thread::Builder::new()
            .name("ede-folder-list".into())
            .spawn(move || {
                while let Ok((id, request)) = inbox.recv() {
                    if work(&root, id, request, &outbox).is_err() {
                        break;
                    }
                }
            });
        Self::with(Worker::Here(requests), results)
    }

    /// Start the workers for folders under `root` of a server.
    pub(crate) fn on_server(root: PathBuf) -> Self {
        let (workers, results) = remote::Workers::start(root);
        Self::with(Worker::There(workers, None), results)
    }

    fn with(worker: Worker, results: Receiver<Reply>) -> Self {
        Self {
            worker,
            results,
            sent: std::cell::Cell::new(0),
        }
    }

    /// Use this connection from now on, or none. Whether there is a new one,
    /// which nothing was asked over.
    pub(crate) fn connect(&mut self, now: Option<Files>) -> bool {
        let Worker::There(_, files) = &mut self.worker else {
            return false;
        };
        let is_new = match (&now, &*files) {
            (Some(now), Some(before)) => !now.is_same(before),
            (now, _) => now.is_some(),
        };
        *files = now;
        is_new
    }

    /// Number `request` and send it to the worker.
    fn send(&self, request: Request) -> Result<(), Request> {
        let id = self.sent.get() + 1;
        self.sent.set(id);
        match &self.worker {
            Worker::Here(requests) => requests.send((id, request)).map_err(|error| error.0.1),
            Worker::There(_, None) => Ok(()),
            Worker::There(workers, Some(files)) => workers.send(id, files, request),
        }
    }

    /// The number of the last request sent, 0 before the first. A listing
    /// numbered above it answers a request made after this call.
    pub(crate) fn sent(&self) -> u64 {
        self.sent.get()
    }

    /// Ask for `folder` (root-relative) to be listed.
    pub(crate) fn request(&self, folder: PathBuf) -> Result<(), PathBuf> {
        self.send(Request::List(folder))
            .map_err(|request| match request {
                Request::List(folder) => folder,
                _ => unreachable!("sent a listing"),
            })
    }

    /// Ask for the given listed folders to be checked for outside changes.
    /// Returns whether the worker accepted it.
    pub(crate) fn check(&self, folders: Vec<Check>) -> bool {
        self.send(Request::Check(folders)).is_ok()
    }

    /// A finished request, if one is ready.
    pub(crate) fn poll(&self) -> Option<Reply> {
        self.results.try_recv().ok()
    }

    /// One whose answers a test gives itself.
    #[cfg(test)]
    pub(crate) fn answered_by(results: Receiver<Reply>) -> Self {
        Self::with(Worker::Here(mpsc::channel().0), results)
    }

    /// Make the worker stop when it reaches this point in its queue, until
    /// the returned barrier is waited on. Tests use it to order listings
    /// against the input thread without sleeping: holding the barrier keeps
    /// every later request unanswered, and waiting on it at once returns
    /// when everything asked before has been answered.
    #[cfg(test)]
    pub(crate) fn pause(&self) -> std::sync::Arc<std::sync::Barrier> {
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        self.send(Request::Pause(barrier.clone()))
            .expect("a running worker");
        barrier
    }
}

/// Carry out request number `id` for folders under `root`. Fails when
/// nobody is listening any more.
fn work(root: &Path, id: u64, request: Request, outbox: &Sender<Reply>) -> Result<(), ()> {
    match request {
        Request::List(folder) => {
            let listed = list_contents(&root.join(&folder));
            outbox
                .send(Reply::Listed(id, folder, listed))
                .map_err(|_| ())
        }
        Request::Check(folders) => {
            for Check {
                folder,
                stamp,
                links,
            } in folders
            {
                let path = root.join(&folder);
                let stale = match stamp {
                    Some(stamp) => Stamp::read(&path).ok().is_none_or(|now| stamp.stale(&now)),
                    None => true,
                } || links.iter().any(|(name, kind, link)| {
                    let (now_kind, now_link) = resolve(&path.join(name));
                    (now_kind, &now_link) != (*kind, link)
                });
                if stale {
                    let listed = list_contents(&path);
                    outbox
                        .send(Reply::Listed(id, folder, listed))
                        .map_err(|_| ())?;
                }
            }
            outbox.send(Reply::Checked).map_err(|_| ())
        }
        #[cfg(test)]
        Request::Pause(barrier) => {
            barrier.wait();
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    fn names(entries: &[Entry]) -> Vec<String> {
        entries.iter().map(|e| display_name(&e.name)).collect()
    }

    #[test]
    fn listing_puts_folders_first_ignores_case_and_breaks_ties_by_bytes() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        for folder in ["beta", "Alpha", "zeta"] {
            fs::create_dir(root.join(folder)).unwrap();
        }
        // macOS volumes usually fold case, so names that differ only by
        // case are checked in memory below rather than on disk.
        for file in ["b.txt", "A.txt", ".hidden", "Zed"] {
            fs::write(root.join(file), "").unwrap();
        }
        let entries = list(root).unwrap();
        assert_eq!(
            names(&entries),
            ["Alpha", "beta", "zeta", ".hidden", "A.txt", "b.txt", "Zed"]
        );
        assert_eq!(entries[0].kind, Kind::Folder);
        assert_eq!(entries[3].kind, Kind::File);

        let mut entries: Vec<Entry> = ["b.txt", "a.txt", "A.txt"]
            .into_iter()
            .map(|name| Entry {
                name: name.into(),
                kind: Kind::File,
                link: None,
            })
            .collect();
        sort(&mut entries);
        assert_eq!(names(&entries), ["A.txt", "a.txt", "b.txt"]);
    }

    /// A list that was cut short does not say what is gone.
    #[test]
    fn a_cut_listing_collapses_nothing() {
        let mut tree = Tree::new(&["far".into()], true);
        tree.wanted();
        let near = || Entry {
            name: "near".into(),
            kind: Kind::Folder,
            link: None,
        };
        for (is_cut, expanded) in [(true, vec![PathBuf::from("far")]), (false, vec![])] {
            let contents = Contents {
                is_cut,
                ..vec![near()].into()
            };
            tree.install(PathBuf::new(), Ok(contents));
            assert_eq!(tree.expanded(), expanded);
        }
    }

    #[test]
    fn non_utf8_names_display_lossily_and_keep_their_bytes() {
        let fixture = tempfile::tempdir().unwrap();
        let name = OsString::from_vec(b"caf\xe9".to_vec());
        // Linux keeps any bytes; macOS refuses names that are not UTF-8, so
        // there the listing step is skipped and the entry is built directly.
        let entries = match fs::write(fixture.path().join(&name), "") {
            Ok(()) => list(fixture.path()).unwrap(),
            Err(error) if error.raw_os_error() == Some(nix::libc::EILSEQ) => vec![Entry {
                name: name.clone(),
                kind: Kind::File,
                link: None,
            }],
            Err(error) => panic!("{error}"),
        };
        assert_eq!(entries[0].name, name);
        let mut tree = Tree::new(&[], true);
        tree.wanted();
        tree.apply(PathBuf::new(), Ok(entries));
        let row = &tree.rows()[0];
        assert_eq!(row.label(), "caf\u{fffd}");
        assert_eq!(row.path().unwrap().as_os_str(), name.as_os_str());
    }

    #[test]
    fn special_files_are_listed_as_unopenable_entries() {
        let fixture = tempfile::tempdir().unwrap();
        let fifo = fixture.path().join("pipe");
        nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
        std::os::unix::fs::symlink(
            fixture.path().join("missing"),
            fixture.path().join("dangling"),
        )
        .unwrap();
        let entries = list(fixture.path()).unwrap();
        assert!(entries.iter().all(|entry| entry.kind == Kind::Special));
    }

    #[test]
    fn unreadable_folders_report_a_short_reason() {
        let fixture = tempfile::tempdir().unwrap();
        assert_eq!(list(&fixture.path().join("missing")), Err(NOT_FOUND.into()));
        let file = fixture.path().join("file");
        fs::write(&file, "").unwrap();
        assert_eq!(list(&file), Err("Not a folder".into()));
    }

    fn entries(spec: &[(&str, Kind)]) -> Vec<Entry> {
        spec.iter()
            .map(|(name, kind)| Entry {
                name: (*name).into(),
                kind: *kind,
                link: None,
            })
            .collect()
    }

    fn labels(tree: &Tree) -> Vec<String> {
        tree.rows()
            .iter()
            .map(|row| format!("{}{}", "  ".repeat(row.depth), row.label()))
            .collect()
    }

    #[test]
    fn folders_list_once_when_expanded_and_show_loading_and_errors() {
        let mut tree = Tree::new(&[], true);
        assert_eq!(labels(&tree), ["loading…"]);
        assert_eq!(tree.wanted(), [PathBuf::new()]);
        assert!(
            tree.wanted().is_empty(),
            "a loading folder is not asked twice"
        );
        tree.apply(
            PathBuf::new(),
            Ok(entries(&[
                ("src", Kind::Folder),
                ("locked", Kind::Folder),
                ("a", Kind::File),
            ])),
        );
        assert_eq!(labels(&tree), ["src", "locked", "a"]);
        assert!(tree.set_expanded(Path::new("src"), true));
        assert_eq!(tree.wanted(), [PathBuf::from("src")]);
        assert_eq!(labels(&tree), ["src", "  loading…", "locked", "a"]);
        tree.apply("src".into(), Ok(entries(&[("main.rs", Kind::File)])));
        tree.set_expanded(Path::new("locked"), true);
        tree.wanted();
        tree.apply("locked".into(), Err("Permission denied".into()));
        assert_eq!(
            labels(&tree),
            ["src", "  main.rs", "locked", "  Permission denied", "a"]
        );
        // Collapse and re-expand keeps the listing; a failed one is retried.
        tree.set_expanded(Path::new("src"), false);
        tree.set_expanded(Path::new("src"), true);
        tree.set_expanded(Path::new("locked"), false);
        tree.set_expanded(Path::new("locked"), true);
        assert_eq!(tree.wanted(), [PathBuf::from("locked")]);
    }

    #[test]
    fn hidden_names_and_the_entry_limit() {
        let mut tree = Tree::new(&[], false);
        tree.wanted();
        let mut many = entries(&[(".git", Kind::Folder), (".env", Kind::File)]);
        for index in 0..ENTRY_LIMIT + 2 {
            many.push(Entry {
                name: format!("f{index:05}").into(),
                kind: Kind::File,
                link: None,
            });
        }
        tree.apply(PathBuf::new(), Ok(many));
        assert_eq!(tree.rows().len(), ENTRY_LIMIT + 1);
        assert_eq!(tree.rows()[0].label(), "f00000");
        assert_eq!(tree.rows()[ENTRY_LIMIT].label(), "… 2 more not shown");
        tree.set_show_hidden(true);
        assert_eq!(tree.rows()[0].label(), ".git");
        assert_eq!(tree.rows()[ENTRY_LIMIT].label(), "… 4 more not shown");
    }

    #[test]
    fn restored_folders_that_vanished_are_dropped_silently() {
        let mut tree = Tree::new(&["gone".into(), "kept".into()], true);
        tree.wanted();
        tree.apply(
            PathBuf::new(),
            Ok(entries(&[("gone", Kind::Folder), ("kept", Kind::Folder)])),
        );
        assert_eq!(
            tree.wanted(),
            [PathBuf::from("gone"), PathBuf::from("kept")]
        );
        tree.apply("gone".into(), Err(NOT_FOUND.into()));
        tree.apply("kept".into(), Ok(vec![]));
        assert_eq!(tree.expanded(), [PathBuf::from("kept")]);
        // Restored folders missing from their parent's listing are dropped
        // with their restored descendants.
        let mut absent = Tree::new(&["old".into(), "old/deep".into(), "kept".into()], true);
        absent.wanted();
        absent.apply(
            PathBuf::new(),
            Ok(entries(&[("kept", Kind::Folder), ("old", Kind::File)])),
        );
        assert_eq!(absent.expanded(), [PathBuf::from("kept")]);
        assert_eq!(labels(&tree), ["gone", "kept"]);
        // A folder the user expands that is missing shows the error.
        tree.set_expanded(Path::new("gone"), true);
        tree.wanted();
        tree.apply("gone".into(), Err(NOT_FOUND.into()));
        assert_eq!(labels(&tree), ["gone", &format!("  {NOT_FOUND}"), "kept"]);
    }

    #[test]
    fn the_lister_lists_off_thread() {
        let fixture = tempfile::tempdir().unwrap();
        fs::create_dir(fixture.path().join("sub")).unwrap();
        fs::write(fixture.path().join("sub/x"), "").unwrap();
        let lister = Lister::new(fixture.path().to_path_buf());
        lister.request("sub".into()).unwrap();
        let deadline = crate::test_support::deadline();
        let listed = loop {
            if let Some(listed) = lister.poll() {
                break listed;
            }
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(std::time::Duration::from_millis(5));
        };
        let Reply::Listed(1, folder, contents) = listed else {
            panic!("expected a listing");
        };
        assert_eq!(folder, PathBuf::from("sub"));
        let contents = contents.unwrap();
        assert_eq!(names(&contents.entries), ["x"]);
        assert!(contents.stamp.is_some());
    }

    use std::os::unix::fs::symlink;

    fn entry<'a>(entries: &'a [Entry], name: &str) -> &'a Entry {
        entries
            .iter()
            .find(|entry| entry.name == name)
            .unwrap_or_else(|| panic!("no {name}"))
    }

    fn mark(tree: &Tree, path: &str) -> Mark {
        let index = tree.index_of(Path::new(path)).expect(path);
        match &tree.rows()[index].kind {
            RowKind::Entry { mark, .. } => mark.clone(),
            other => panic!("{other:?}"),
        }
    }

    /// L1: links to a file, a folder inside and outside the root, a broken
    /// link, and chains of three and four links.
    #[test]
    fn links_resolve_within_three_hops() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("root");
        let outside = fixture.path().join("outside");
        fs::create_dir_all(root.join("dir")).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(root.join("real.txt"), "x").unwrap();
        fs::write(outside.join("far.txt"), "x").unwrap();
        symlink("real.txt", root.join("to_file")).unwrap();
        symlink("dir", root.join("to_dir")).unwrap();
        symlink(&outside, root.join("to_outside")).unwrap();
        symlink("../missing.txt", root.join("broken")).unwrap();
        // three → c3 → c2 → c1 → real.txt is three links after `three`:
        // `chain3` is a → b → c → target.
        symlink("real.txt", root.join("c1")).unwrap();
        symlink("c1", root.join("c2")).unwrap();
        symlink("c2", root.join("chain3")).unwrap();
        symlink("chain3", root.join("chain4")).unwrap();
        let entries = list(&root).unwrap();
        let file = entry(&entries, "to_file");
        assert_eq!(
            (file.kind, &file.link),
            (Kind::File, &Some(Link::Resolved(None)))
        );
        assert_eq!(entry(&entries, "to_dir").kind, Kind::Folder);
        let outside_link = entry(&entries, "to_outside");
        assert_eq!(outside_link.kind, Kind::Folder);
        let metadata = fs::metadata(&outside).unwrap();
        assert_eq!(
            outside_link.link,
            Some(Link::Resolved(Some(Identity::Here(
                metadata.dev(),
                metadata.ino()
            ))))
        );
        let broken = entry(&entries, "broken");
        assert_eq!(broken.kind, Kind::Special);
        assert_eq!(
            broken.link.as_ref().unwrap().problem().as_deref(),
            Some("Broken link to ../missing.txt")
        );
        assert_eq!(entry(&entries, "chain3").kind, Kind::File);
        let four = entry(&entries, "chain4");
        assert_eq!(
            (four.kind, &four.link),
            (Kind::Special, &Some(Link::TooMany))
        );
        assert_eq!(
            four.link.as_ref().unwrap().problem().as_deref(),
            Some("Too many links")
        );
        // F09: links met in the target's folder components count too.
        // `via3` → p2/far.txt passes p2 → p3 → real (three links);
        // `via4` → p1/far.txt passes p1 → p2 → p3 → real (four).
        fs::create_dir(outside.join("real")).unwrap();
        fs::write(outside.join("real/far.txt"), "x").unwrap();
        symlink("p2", outside.join("p1")).unwrap();
        symlink("p3", outside.join("p2")).unwrap();
        symlink("real", outside.join("p3")).unwrap();
        symlink("../outside/p2/far.txt", root.join("via3")).unwrap();
        symlink("../outside/p1/far.txt", root.join("via4")).unwrap();
        symlink("../outside/p1", root.join("via4_dir")).unwrap();
        symlink("../outside/p3/../real/far.txt", root.join("via_dotdot")).unwrap();
        let entries = list(&root).unwrap();
        assert_eq!(entry(&entries, "via3").kind, Kind::File);
        assert_eq!(entry(&entries, "via4").link, Some(Link::TooMany));
        assert_eq!(entry(&entries, "via4_dir").link, Some(Link::TooMany));
        // `..` after a link component leaves the link's target, as the
        // kernel does: p3 → real, then `..` is `outside`.
        assert_eq!(entry(&entries, "via_dotdot").kind, Kind::File);
        // A plain entry is not a link; links keep their place in the order.
        assert_eq!(entry(&entries, "real.txt").link, None);
        assert_eq!(
            names(&entries)[..3],
            ["dir", "to_dir", "to_outside"],
            "linked folders sort with folders"
        );

        // In the tree: italic links, red problems; a folder outside the
        // root expands one level like any other.
        let mut tree = Tree::new(&[], true);
        tree.wanted();
        tree.apply_listing(PathBuf::new(), list_contents(&root));
        assert_eq!(mark(&tree, "to_file"), Mark::Link);
        assert_eq!(mark(&tree, "real.txt"), Mark::Plain);
        assert_eq!(
            mark(&tree, "broken"),
            Mark::Problem("Broken link to ../missing.txt".into())
        );
        assert!(tree.set_expanded(Path::new("to_outside"), true));
        assert_eq!(tree.wanted(), [PathBuf::from("to_outside")]);
        tree.apply_listing("to_outside".into(), list_contents(&root.join("to_outside")));
        assert!(labels(&tree).contains(&"  far.txt".to_string()));
    }

    /// An unreadable link chain explains itself.
    #[test]
    fn unreadable_link_targets_report_the_reason() {
        let fixture = tempfile::tempdir().unwrap();
        let (kind, link) = resolve(&fixture.path().join("not-a-link"));
        assert_eq!(kind, Kind::Special);
        assert!(matches!(link, Link::Unreadable(_)), "{link:?}");
        assert!(
            link.problem()
                .unwrap()
                .starts_with("Cannot read link target: ")
        );
    }

    /// A link whose target passes through a file (`f.txt/..`, `f.txt/x`)
    /// cannot be followed, as the kernel says "Not a directory": it is an
    /// unopenable entry, never a folder to expand. A link to a FIFO is
    /// resolved but not a file.
    #[test]
    fn links_through_a_file_component_or_to_a_fifo_cannot_be_opened() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        fs::write(root.join("f.txt"), "x").unwrap();
        nix::unistd::mkfifo(&root.join("fifo"), nix::sys::stat::Mode::S_IRWXU).unwrap();
        symlink("f.txt/..", root.join("up")).unwrap();
        symlink("f.txt/x", root.join("into")).unwrap();
        symlink("fifo", root.join("pipe")).unwrap();
        for name in ["up", "into"] {
            let (kind, link) = resolve(&root.join(name));
            assert_eq!(kind, Kind::Special, "{name}");
            assert!(matches!(link, Link::Unreadable(_)), "{name}: {link:?}");
            assert!(
                link.problem()
                    .unwrap()
                    .starts_with("Cannot read link target: "),
                "{name}: {link:?}"
            );
        }
        assert_eq!(
            resolve(&root.join("pipe")),
            (Kind::Special, Link::Resolved(None))
        );
        let entries = list(root).unwrap();
        assert_eq!(entry(&entries, "up").kind, Kind::Special);
        assert_eq!(entry(&entries, "pipe").kind, Kind::Special);
    }

    /// Without permission, a folder that cannot be listed says so in short
    /// (the row text is tested with `Tree::apply` above), and a link into it
    /// reports the reason. (A privileged user can read
    /// them, so this runs only without privileges, as in CI.)
    #[test]
    fn a_permission_denied_folder_and_link_show_the_reason() {
        use std::os::unix::fs::PermissionsExt;
        if nix::unistd::geteuid().is_root() {
            return;
        }
        struct Restore(PathBuf);
        impl Drop for Restore {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
            }
        }
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        let locked = root.join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("inside"), "x").unwrap();
        symlink("locked/inside", root.join("link")).unwrap();
        let _restore = Restore(locked.clone());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        assert_eq!(list(&locked), Err("Permission denied".into()));
        let (kind, link) = resolve(&root.join("link"));
        assert_eq!(kind, Kind::Special);
        assert_eq!(link, Link::Unreadable("Permission denied".into()));
        assert_eq!(
            link.problem().as_deref(),
            Some("Cannot read link target: Permission denied")
        );
    }

    /// L2: links to the root, to the folder holding them and to a parent
    /// are loops only when they lead to a folder in the displayed path.
    #[test]
    fn loops_are_marked_only_for_ancestors() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("root");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir(root.join("other")).unwrap();
        symlink(".", root.join("to_root")).unwrap();
        symlink("..", root.join("to_parent")).unwrap();
        symlink("..", root.join("sub/up")).unwrap();
        symlink(".", root.join("sub/here")).unwrap();
        symlink("../other", root.join("sub/sibling")).unwrap();
        let mut tree = Tree::new(&["sub".into(), "to_root".into()], true);
        assert_eq!(tree.wanted(), [PathBuf::new()]);
        tree.apply_listing(PathBuf::new(), list_contents(&root));
        // The saved `to_root` is never asked for.
        assert_eq!(tree.wanted(), [PathBuf::from("sub")]);
        tree.apply_listing("sub".into(), list_contents(&root.join("sub")));
        assert!(tree.wanted().is_empty());
        assert_eq!(mark(&tree, "to_root"), Mark::Loop);
        assert_eq!(mark(&tree, "sub/up"), Mark::Loop);
        assert_eq!(mark(&tree, "sub/here"), Mark::Loop);
        assert_eq!(mark(&tree, "sub/sibling"), Mark::Link);
        // The root's parent is outside the displayed path: not a loop.
        assert_eq!(mark(&tree, "to_parent"), Mark::Link);
        // Loops refuse to expand; the others expand one level.
        assert!(!tree.set_expanded(Path::new("sub/up"), true));
        assert!(tree.set_expanded(Path::new("sub/sibling"), true));
        assert_eq!(tree.wanted(), [PathBuf::from("sub/sibling")]);
        tree.apply_listing(
            "sub/sibling".into(),
            list_contents(&root.join("sub/sibling")),
        );
        // Inside `to_parent` the root itself appears and is not a loop
        // there: only folders above in the displayed path count.
        assert!(tree.set_expanded(Path::new("to_parent"), true));
        tree.wanted();
        tree.apply_listing("to_parent".into(), list_contents(&root.join("to_parent")));
        assert_eq!(mark(&tree, "to_parent/root"), Mark::Plain);
        let row = tree.index_of(Path::new("to_root")).unwrap();
        assert!(matches!(
            tree.rows()[row].kind,
            RowKind::Entry {
                expanded: false,
                ..
            }
        ));
    }

    /// L3: a listing again drops expanded folders that vanished; a shown
    /// folder that is gone is removed with its row.
    #[test]
    fn relisting_forgets_vanished_folders() {
        let mut tree = Tree::new(&["a".into(), "a/deep".into(), "b".into()], true);
        tree.wanted();
        tree.apply(
            PathBuf::new(),
            Ok(entries(&[("a", Kind::Folder), ("b", Kind::Folder)])),
        );
        tree.wanted();
        tree.apply("a".into(), Ok(entries(&[("deep", Kind::Folder)])));
        tree.apply("b".into(), Ok(entries(&[("x", Kind::File)])));
        tree.wanted();
        tree.apply("a/deep".into(), Ok(vec![]));
        assert_eq!(labels(&tree), ["a", "  deep", "b", "  x"]);
        // `a` vanished: listing the root again forgets it and below.
        assert!(tree.apply(PathBuf::new(), Ok(entries(&[("b", Kind::Folder)]))));
        assert_eq!(tree.expanded(), [PathBuf::from("b")]);
        assert_eq!(labels(&tree), ["b", "  x"]);
        // `b` reported missing after being shown: its parent is listed
        // again, and that listing removes it.
        assert!(!tree.apply("b".into(), Err(NOT_FOUND.into())));
        assert_eq!(labels(&tree), ["b", "  x"]);
        assert_eq!(tree.take_relists(), [PathBuf::new()]);
        assert!(tree.take_relists().is_empty());
        assert!(tree.apply(PathBuf::new(), Ok(vec![])));
        assert!(tree.expanded().is_empty());
        assert!(labels(&tree).is_empty());
        // A changed listing with the same entries changes nothing.
        let revision = tree.revision();
        assert!(!tree.apply(PathBuf::new(), Ok(vec![])));
        assert_eq!(tree.revision(), revision);
    }

    /// L4: a root that cannot be listed keeps the expanded folders and
    /// restores them when it lists again.
    #[test]
    fn a_failing_root_keeps_and_restores_the_expanded_set() {
        let mut tree = Tree::new(&["a".into(), "gone".into()], true);
        tree.wanted();
        tree.apply(
            PathBuf::new(),
            Ok(entries(&[("a", Kind::Folder), ("gone", Kind::Folder)])),
        );
        tree.wanted();
        tree.apply("a".into(), Ok(entries(&[("f", Kind::File)])));
        tree.apply("gone".into(), Ok(vec![]));
        assert!(!tree.apply(PathBuf::new(), Err(NOT_FOUND.into())));
        assert_eq!(tree.root_error(), Some(NOT_FOUND));
        assert_eq!(tree.expanded().len(), 2);
        // A late listing from before the failure changes nothing.
        assert!(!tree.apply("a".into(), Err(NOT_FOUND.into())));
        assert_eq!(tree.expanded().len(), 2);
        // Refresh only retries the root while it fails.
        assert_eq!(tree.refreshable(), [PathBuf::new()]);
        tree.apply(PathBuf::new(), Ok(entries(&[("a", Kind::Folder)])));
        assert_eq!(tree.root_error(), None);
        assert_eq!(tree.expanded(), [PathBuf::from("a")]);
        assert_eq!(tree.wanted(), [PathBuf::from("a")]);
        tree.apply("a".into(), Ok(entries(&[("f", Kind::File)])));
        assert_eq!(labels(&tree), ["a", "  f"]);
    }

    /// Stamps change with the folder's contents, and a folder changed just
    /// before it was listed is checked again regardless.
    #[test]
    fn stamps_notice_changes_and_unsettled_folders() {
        let fixture = tempfile::tempdir().unwrap();
        let stamp = Stamp::read(fixture.path()).unwrap();
        assert!(stamp.unsettled, "just created");
        assert!(stamp.stale(&Stamp::read(fixture.path()).unwrap()));
        // An aged folder is settled, and its next change moves its times
        // whatever the file system's timestamp granularity.
        age(fixture.path());
        let stamp = Stamp::read(fixture.path()).unwrap();
        assert!(!stamp.unsettled);
        assert!(!stamp.stale(&Stamp::read(fixture.path()).unwrap()));
        fs::write(fixture.path().join("new"), "").unwrap();
        assert!(stamp.stale(&Stamp::read(fixture.path()).unwrap()));
    }

    /// Set `folder`'s modification time an hour back, so its stamp is
    /// settled and a later change differs from it by far more than one
    /// timestamp tick (coarse on older kernels and some file systems).
    fn age(folder: &Path) {
        let old = SystemTime::now() - Duration::from_secs(3600);
        fs::File::open(folder).unwrap().set_modified(old).unwrap();
    }

    fn reply(lister: &Lister) -> Reply {
        let deadline = crate::test_support::deadline();
        loop {
            if let Some(reply) = lister.poll() {
                return reply;
            }
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// A check lists only changed or unreadable folders, then says so.
    #[test]
    fn checks_list_only_changed_folders() {
        let fixture = tempfile::tempdir().unwrap();
        for folder in ["same", "changed", "gone"] {
            fs::create_dir(fixture.path().join(folder)).unwrap();
        }
        let settled = |folder: &str| {
            age(&fixture.path().join(folder));
            let stamp = Stamp::read(&fixture.path().join(folder)).unwrap();
            assert!(!stamp.unsettled);
            Check {
                folder: PathBuf::from(folder),
                stamp: Some(stamp),
                links: Vec::new(),
            }
        };
        let check = vec![settled("same"), settled("changed"), settled("gone")];
        fs::write(fixture.path().join("changed/new"), "").unwrap();
        fs::remove_dir(fixture.path().join("gone")).unwrap();
        let lister = Lister::new(fixture.path().to_path_buf());
        assert!(lister.check(check));
        let Reply::Listed(1, folder, Ok(contents)) = reply(&lister) else {
            panic!("expected the changed listing");
        };
        assert_eq!(folder, PathBuf::from("changed"));
        assert_eq!(names(&contents.entries), ["new"]);
        let Reply::Listed(1, folder, Err(error)) = reply(&lister) else {
            panic!("expected the vanished folder");
        };
        assert_eq!(
            (folder, error),
            (PathBuf::from("gone"), NOT_FOUND.to_string())
        );
        assert!(matches!(reply(&lister), Reply::Checked));
    }

    /// A listing asked for under a folder's old name must not leave the
    /// renamed folder (or a folder inside it) loading forever: it is asked
    /// for again under the new name, and the answer to the old request,
    /// which names a folder the tree no longer has, is ignored.
    #[test]
    fn a_rename_while_listing_asks_for_the_folder_again() {
        let mut tree = Tree::new(&[], true);
        tree.wanted();
        tree.apply(
            PathBuf::new(),
            Ok(entries(&[("a", Kind::Folder), ("c", Kind::Folder)])),
        );
        assert!(tree.set_expanded(Path::new("a"), true));
        assert_eq!(tree.wanted(), [PathBuf::from("a")]);
        tree.renamed(Path::new("a"), Path::new("b"));
        // The worker answers the request it was given, under the old name.
        tree.apply("a".into(), Err(NOT_FOUND.into()));
        assert!(!tree.failed(Path::new("a")), "no listing is kept for it");
        assert_eq!(
            tree.wanted(),
            [PathBuf::from("b")],
            "the renamed folder is asked for again"
        );
        tree.apply("b".into(), Ok(entries(&[("deep", Kind::Folder)])));
        assert_eq!(labels(&tree), ["b", "  deep", "c"]);

        // The same for a folder inside the renamed one.
        assert!(tree.set_expanded(Path::new("b/deep"), true));
        assert_eq!(tree.wanted(), [PathBuf::from("b/deep")]);
        tree.renamed(Path::new("b"), Path::new("d"));
        tree.apply("b/deep".into(), Ok(entries(&[("stale", Kind::File)])));
        assert_eq!(labels(&tree), ["c", "d", "  deep", "    loading…"]);
        assert_eq!(tree.wanted(), [PathBuf::from("d/deep")]);
        tree.apply("d/deep".into(), Ok(entries(&[("x", Kind::File)])));
        assert_eq!(labels(&tree), ["c", "d", "  deep", "    x"]);

        // An answer for a folder that was deleted meanwhile is ignored too.
        tree.removed(Path::new("d"));
        tree.apply("d".into(), Ok(entries(&[("late", Kind::File)])));
        assert!(!tree.listed(Path::new("d")));
        assert_eq!(labels(&tree), ["c"]);
    }

    /// A collapsed folder that vanished outside keeps its listing. A folder
    /// renamed to that name later brings its own listing with it.
    #[test]
    fn a_rename_replaces_a_stale_listing_at_the_new_name() {
        let mut tree = Tree::new(&[], true);
        tree.wanted();
        tree.apply(
            PathBuf::new(),
            Ok(entries(&[("a", Kind::Folder), ("c", Kind::Folder)])),
        );
        for (folder, file) in [("a", "x"), ("c", "old")] {
            tree.set_expanded(Path::new(folder), true);
            tree.wanted();
            tree.apply(folder.into(), Ok(entries(&[(file, Kind::File)])));
        }
        tree.set_expanded(Path::new("c"), false);
        tree.apply(PathBuf::new(), Ok(entries(&[("a", Kind::Folder)])));
        assert!(tree.listed(Path::new("c")), "kept while collapsed");
        tree.renamed(Path::new("a"), Path::new("c"));
        assert_eq!(labels(&tree), ["c", "  x"]);
    }
}
