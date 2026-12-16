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

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender},
    thread,
};

/// Entries shown per folder; the rest are summarized in a final row.
pub(crate) const ENTRY_LIMIT: usize = 5_000;

/// What a directory entry is, following symlinks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Kind {
    Folder,
    File,
    /// A socket, FIFO, device, or a symlink whose target is missing: shown as
    /// a file that cannot be opened.
    Special,
}

/// One child of a listed folder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Entry {
    /// The native file name; display uses a lossy copy.
    pub(crate) name: OsString,
    pub(crate) kind: Kind,
}

impl Entry {
    /// Names starting with `.` are hidden when Show hidden files is off.
    fn hidden(&self) -> bool {
        self.name.as_bytes().first() == Some(&b'.')
    }
}

/// The known state of one folder's children.
#[derive(Clone, Debug)]
enum Listing {
    Loading,
    Loaded(Vec<Entry>),
    Failed(String),
}

/// What one visible row shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RowKind {
    /// A file or folder at `path` (relative to the root).
    Entry {
        path: PathBuf,
        kind: Kind,
        expanded: bool,
    },
    /// The dim `loading…` child of a folder being listed.
    Loading,
    /// The dim error child of a folder that cannot be listed.
    Error(String),
    /// The dim `… N more not shown` child of a large folder.
    More(usize),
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
            RowKind::Error(message) => message.clone(),
            RowKind::More(count) => format!("… {count} more not shown"),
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
        };
        tree.rebuild();
        tree
    }

    /// Folders that are expanded and visible but have no listing yet, root
    /// first. Each is marked loading; list it and pass the result to
    /// [`Tree::apply`].
    pub(crate) fn wanted(&mut self) -> Vec<PathBuf> {
        let mut wanted = Vec::new();
        self.collect_wanted(PathBuf::new(), &mut wanted);
        for path in &wanted {
            self.listings.insert(path.clone(), Listing::Loading);
        }
        if !wanted.is_empty() {
            self.rebuild();
        }
        wanted
    }

    fn collect_wanted(&self, folder: PathBuf, wanted: &mut Vec<PathBuf>) {
        match self.listings.get(&folder) {
            None => wanted.push(folder),
            Some(Listing::Loaded(entries)) => {
                for entry in entries {
                    let path = folder.join(&entry.name);
                    if entry.kind == Kind::Folder
                        && self.expanded.contains(&path)
                        && self.visible(entry, &path)
                    {
                        self.collect_wanted(path, wanted);
                    }
                }
            }
            Some(_) => {}
        }
    }

    /// Install a listing for `folder`. A restored folder that no longer
    /// exists (missing from its parent's listing, or failing as not found)
    /// is forgotten instead of showing an error.
    pub(crate) fn apply(&mut self, folder: PathBuf, result: Result<Vec<Entry>, String>) {
        let restored = self.restoring.remove(&folder);
        let listing = match result {
            Ok(entries) => {
                // Restored children that are no longer folders here are
                // forgotten, with everything restored below them.
                let gone: Vec<PathBuf> = self
                    .restoring
                    .iter()
                    .filter(|path| {
                        path.parent() == Some(folder.as_path())
                            && !entries.iter().any(|entry| {
                                entry.kind == Kind::Folder
                                    && Some(entry.name.as_os_str()) == path.file_name()
                            })
                    })
                    .cloned()
                    .collect();
                for path in gone {
                    self.restoring.retain(|other| !other.starts_with(&path));
                    self.expanded.retain(|other| !other.starts_with(&path));
                }
                Listing::Loaded(entries)
            }
            Err(message) if restored && message == NOT_FOUND => {
                self.expanded.remove(&folder);
                self.listings.remove(&folder);
                self.rebuild();
                return;
            }
            Err(message) => Listing::Failed(message),
        };
        self.listings.insert(folder, listing);
        self.rebuild();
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
        self.expanded.retain(|folder| !folder.starts_with(path));
        self.restoring.retain(|folder| !folder.starts_with(path));
        self.revealed.retain(|entry| !entry.starts_with(path));
        self.listings.retain(|folder, _| !folder.starts_with(path));
        let parent = path.parent().unwrap_or(Path::new(""));
        if let Some(name) = path.file_name()
            && let Some(Listing::Loaded(entries)) = self.listings.get_mut(parent)
        {
            entries.retain(|entry| entry.name != name);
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
    pub(crate) fn renamed(&mut self, from: &Path, to: &Path) {
        let rebase = |path: &PathBuf| {
            path.strip_prefix(from).ok().map(|rest| {
                if rest.as_os_str().is_empty() {
                    to.to_path_buf()
                } else {
                    to.join(rest)
                }
            })
        };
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
            .map(|(path, listing)| (rebase(&path).unwrap_or(path), listing))
            .collect();
        let parent = from.parent().unwrap_or(Path::new(""));
        if let (Some(old), Some(new)) = (from.file_name(), to.file_name())
            && let Some(Listing::Loaded(entries)) = self.listings.get_mut(parent)
            && let Some(entry) = entries.iter_mut().find(|entry| entry.name == old)
        {
            entry.name = new.to_os_string();
            sort(entries);
        }
        self.rebuild();
    }

    fn rebuild(&mut self) {
        let mut rows = Vec::new();
        self.flatten(Path::new(""), 0, &mut rows);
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

    fn flatten(&self, folder: &Path, depth: usize, rows: &mut Vec<Row>) {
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
                kind: RowKind::Loading,
            }),
            Some(Listing::Failed(message)) => rows.push(Row {
                depth,
                kind: RowKind::Error(message.clone()),
            }),
            Some(Listing::Loaded(entries)) => {
                let mut shown = 0;
                let mut more = 0;
                for entry in entries
                    .iter()
                    .filter(|entry| self.visible(entry, &folder.join(&entry.name)))
                {
                    if shown == ENTRY_LIMIT {
                        more += 1;
                        continue;
                    }
                    shown += 1;
                    let path = folder.join(&entry.name);
                    let expanded = entry.kind == Kind::Folder && self.expanded.contains(&path);
                    rows.push(Row {
                        depth,
                        kind: RowKind::Entry {
                            path: path.clone(),
                            kind: entry.kind,
                            expanded,
                        },
                    });
                    if matches!(&self.draft, Some((Draft::Rename(renamed), _)) if *renamed == path)
                    {
                        self.push_draft_error(depth, rows);
                    }
                    if expanded {
                        self.flatten(&path, depth + 1, rows);
                    }
                }
                if more > 0 {
                    rows.push(Row {
                        depth,
                        kind: RowKind::More(more),
                    });
                }
            }
        }
    }
}

/// The error text of a folder that no longer exists.
const NOT_FOUND: &str = "Folder not found";

/// A short, user-facing reason a folder cannot be listed.
fn reason(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => NOT_FOUND.into(),
        io::ErrorKind::PermissionDenied => "Permission denied".into(),
        io::ErrorKind::NotADirectory => "Not a folder".into(),
        _ => error.to_string(),
    }
}

/// List the direct children of `folder`, sorted for display: folders, then
/// everything else, each by name ignoring case with a byte comparison as
/// the tie break. Symlinks are classified by what they point to.
pub(crate) fn list(folder: &Path) -> Result<Vec<Entry>, String> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(folder).map_err(|error| reason(&error))? {
        let Ok(entry) = entry else {
            continue;
        };
        let kind = match fs::metadata(entry.path()) {
            Ok(metadata) if metadata.is_dir() => Kind::Folder,
            Ok(metadata) if metadata.is_file() => Kind::File,
            _ => Kind::Special,
        };
        entries.push(Entry {
            name: entry.file_name(),
            kind,
        });
    }
    sort(&mut entries);
    Ok(entries)
}

/// Folders first, then by lowercase name, then by native bytes.
fn sort(entries: &mut [Entry]) {
    entries.sort_by_cached_key(|entry| {
        (
            entry.kind != Kind::Folder,
            entry.name.to_string_lossy().to_lowercase(),
            entry.name.as_bytes().to_vec(),
        )
    });
}

/// A finished listing: the folder (root-relative) and its entries or error.
pub(crate) type Listed = (PathBuf, Result<Vec<Entry>, String>);

/// Lists folders of one root on a worker thread, in request order.
///
/// Dropping the lister stops the worker after its current listing.
pub(crate) struct Lister {
    requests: Sender<PathBuf>,
    results: Receiver<Listed>,
}

impl Lister {
    /// Start a worker for folders under `root`.
    pub(crate) fn new(root: PathBuf) -> Self {
        let (requests, inbox) = mpsc::channel::<PathBuf>();
        let (outbox, results) = mpsc::channel();
        let spawned = thread::Builder::new()
            .name("ede-folder-list".into())
            .spawn(move || {
                while let Ok(folder) = inbox.recv() {
                    let listed = list(&root.join(&folder));
                    if outbox.send((folder, listed)).is_err() {
                        break;
                    }
                }
            });
        if spawned.is_err() {
            // Without a worker, every listing reports the failure.
            let (outbox, results) = mpsc::channel();
            let (requests, inbox) = mpsc::channel::<PathBuf>();
            drop(inbox);
            drop(outbox);
            return Self { requests, results };
        }
        Self { requests, results }
    }

    /// Ask for `folder` (root-relative) to be listed.
    pub(crate) fn request(&self, folder: PathBuf) -> Result<(), PathBuf> {
        self.requests.send(folder).map_err(|error| error.0)
    }

    /// A finished listing, if one is ready.
    pub(crate) fn poll(&self) -> Option<Listed> {
        self.results.try_recv().ok()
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
            })
            .collect();
        sort(&mut entries);
        assert_eq!(names(&entries), ["A.txt", "a.txt", "b.txt"]);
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
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let listed = loop {
            if let Some(listed) = lister.poll() {
                break listed;
            }
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(listed.0, PathBuf::from("sub"));
        assert_eq!(names(&listed.1.unwrap()), ["x"]);
    }
}
