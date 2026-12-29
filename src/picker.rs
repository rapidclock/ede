//! Bounded directory pages and one revocable filesystem worker.

mod field;
mod path;
pub(crate) mod place;

use crate::{
    document::{Cancellation, Error},
    input::CLICK_INTERVAL,
    text::safe,
};
use place::{At, Kind, NoConnection};
use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    io,
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::Instant,
};

pub(crate) use field::{Field, FieldEdit};
pub(crate) use path::paint;
pub(crate) use place::{Place, Remote};

const PAGE_SIZE: usize = 128;

/// Direct native filename, sorted with directories before all other entries.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Entry {
    file: bool,
    pub name: OsString,
}

impl Entry {
    /// Escape terminal control characters and mark browseable directories.
    pub fn label(&self) -> String {
        format!(
            "{}{}",
            safe(&self.name.to_string_lossy()),
            if self.file { "" } else { "/" }
        )
    }
}

/// One sorted page and the boundaries available on either side of it.
#[derive(Clone, Debug)]
pub(crate) struct Page {
    pub directory: PathBuf,
    pub entries: Vec<Entry>,
    pub previous: bool,
    pub next: bool,
    pub prefix: Option<String>,
    /// How many entries were read of a folder that has more.
    pub cut: Option<usize>,
}

#[cfg(test)]
impl Entry {
    /// A directory row, for tests outside this module.
    pub(crate) fn folder(name: &str) -> Self {
        Self {
            file: false,
            name: name.into(),
        }
    }
}

#[cfg(test)]
impl Page {
    /// A complete one-page listing of plain files, for tests outside this module.
    pub(crate) fn files(directory: PathBuf, names: &[&str]) -> Self {
        Self {
            directory,
            entries: names
                .iter()
                .map(|name| Entry {
                    file: true,
                    name: name.into(),
                })
                .collect(),
            previous: false,
            next: false,
            prefix: None,
            cut: None,
        }
    }
}

/// A directory scan begins at an exclusive native filename boundary.
#[derive(Clone, Debug)]
pub(crate) enum Browse {
    First,
    Next(Entry),
    Previous(Entry),
    At(Entry),
}

/// Behavior and labels shared by all file dialogs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mode {
    Open,
    Follow,
    Save,
    Export,
    /// Save or Save As on a remote tab: a new file the tab then becomes.
    SaveRemote,
    /// A copy on this computer, which leaves the tab as it is.
    Copy,
}

impl Mode {
    pub fn destination(self) -> bool {
        !matches!(self, Self::Open | Self::Follow)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Follow => "Follow",
            Self::Save | Self::SaveRemote | Self::Copy => "Save",
            Self::Export => "Export",
        }
    }
}

/// How the worker should interpret an editable path.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Inspect {
    Preview,
    Complete(usize),
    Submit,
}

/// What a login is for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Goal {
    /// The files of the server, which are listed next.
    Files,
    /// What this path names: a file, or a folder.
    Open(PathBuf),
    /// The folder that this path names. No path is the home folder.
    Folder(PathBuf),
}

impl Goal {
    /// The last part of the path that it is for, if there is one.
    pub(crate) fn name(&self) -> Option<String> {
        let (Self::Open(path) | Self::Folder(path)) = self else {
            return None;
        };
        if path.as_os_str().is_empty() {
            return Some("the home folder".into());
        }
        let name = path.file_name().unwrap_or(path.as_os_str());
        Some(safe(&name.to_string_lossy()))
    }
}

/// A revocable operation on either native paths or editable text.
#[derive(Clone, Debug)]
pub(crate) enum Operation {
    /// Wait for the login that the user began, and look for what it is for.
    LogIn(Goal),
    Browse {
        /// No path stands for the home folder.
        directory: PathBuf,
        page: Browse,
        prefix: Option<String>,
        enter: bool,
    },
    Inspect {
        base: PathBuf,
        draft: String,
        mode: Mode,
        purpose: Inspect,
    },
    Activate(PathBuf, Mode),
    Parent(PathBuf),
    /// Check that a path names a folder that can be opened as a folder session.
    Folder(PathBuf),
}

#[derive(Clone, Debug)]
pub(crate) struct Request {
    pub generation: u64,
    pub place: Place,
    pub operation: Operation,
}

/// Text and byte range for highlighting the first invalid draft component.
#[derive(Clone, Debug)]
pub(crate) struct Diagnostic {
    pub message: String,
    pub component: Range<usize>,
}

/// What one Path field component names, which decides its color.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Tint {
    /// An existing, readable directory. Clicking it browses that directory.
    Directory,
    /// An existing regular file named as the final component in Open or Follow.
    File,
    /// The first component that cannot be used, and every component after it.
    Invalid,
}

/// A colored byte range of the Path field. Text outside every segment,
/// including partial or new final names, is drawn without a component color.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Segment {
    pub range: Range<usize>,
    pub tint: Tint,
}

/// Ready-to-display listing, advisory draft result, or checked file target.
#[derive(Clone, Debug)]
pub(crate) enum Outcome {
    LoggedIn,
    Page {
        page: Page,
        enter: bool,
    },
    Draft {
        page: Option<Page>,
        completion: Option<(Range<usize>, String)>,
        diagnostic: Option<Diagnostic>,
        message: Option<&'static str>,
        /// How a valid final component is colored; `None` leaves it plain.
        last: Option<Tint>,
    },
    File(PathBuf),
    /// A file of a server to open, and where its path leads to there.
    Remote(PathBuf, PathBuf),
    /// A listable folder chosen with Open Folder.
    Folder(PathBuf),
}

/// A completed operation for the dialog's current generation.
pub(crate) struct Reply {
    pub generation: u64,
    pub result: Result<Outcome, String>,
}

#[derive(Default)]
struct Mailbox {
    queued: Option<(Request, Cancellation)>,
    active: Option<Cancellation>,
    reply: Option<Reply>,
    stop: bool,
}

/// Replacing a queued request cancels the running operation, even if it is inside I/O.
pub(crate) struct Picker {
    shared: Arc<(Mutex<Mailbox>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl Picker {
    /// Start one filesystem worker with a replaceable request and response slot.
    pub fn new() -> io::Result<Self> {
        Self::with_reader(read)
    }

    fn with_reader(
        reader: impl Fn(&Request, &Cancellation) -> io::Result<Outcome> + Send + 'static,
    ) -> io::Result<Self> {
        let shared = Arc::new((Mutex::new(Mailbox::default()), Condvar::new()));
        let mailbox = shared.clone();
        let worker = thread::Builder::new()
            .name("ede-picker".into())
            .spawn(move || {
                let (lock, wake) = &*mailbox;
                loop {
                    let mut slot = wake
                        .wait_while(lock.lock().unwrap(), |m| m.queued.is_none() && !m.stop)
                        .unwrap();
                    if slot.stop {
                        break;
                    }
                    let (request, cancel) = slot.queued.take().expect("picker request");
                    slot.active = Some(cancel.clone());
                    drop(slot);
                    let result = reader(&request, &cancel).map_err(|error| {
                        let reason = safe(&error.to_string());
                        let path = match &request.operation {
                            _ if NoConnection::is(&error) => return reason,
                            Operation::LogIn(goal) => {
                                let Some(name) = goal.name() else {
                                    return reason;
                                };
                                let server = request.place.hold();
                                let server = server.map_or("", |hold| &hold.server().name);
                                return format!("Open {name} on {server}: {reason}");
                            }
                            Operation::Browse { directory, .. } => directory.to_string_lossy(),
                            Operation::Inspect { draft, .. } => draft.as_str().into(),
                            Operation::Activate(path, _)
                            | Operation::Parent(path)
                            | Operation::Folder(path) => path.to_string_lossy(),
                        };
                        if path.is_empty() {
                            return reason;
                        }
                        format!("{reason} — {}", safe(&path))
                    });
                    let mut slot = lock.lock().unwrap();
                    slot.active = None;
                    if !slot.stop && !cancel.is_cancelled() {
                        slot.reply = Some(Reply {
                            generation: request.generation,
                            result,
                        });
                    }
                }
            })?;
        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }

    /// Give this request sole authority to update the dialog.
    pub fn request(&self, request: Request) {
        let (lock, wake) = &*self.shared;
        let mut slot = lock.lock().unwrap();
        Self::revoke(&mut slot);
        slot.queued = Some((request, Cancellation::default()));
        wake.notify_one();
    }

    /// Revoke pending replies without waiting for a filesystem call.
    pub fn cancel(&self) {
        Self::revoke(&mut self.shared.0.lock().unwrap());
    }

    fn revoke(slot: &mut Mailbox) {
        if let Some(active) = &slot.active {
            active.cancel();
        }
        slot.queued = None;
        slot.reply = None;
    }

    /// Take a completed reply without waiting.
    pub fn poll(&self) -> Option<Reply> {
        self.shared.0.lock().unwrap().reply.take()
    }

    /// Stop admissions and return the worker to join after terminal restoration.
    pub fn shutdown(mut self) -> Option<JoinHandle<()>> {
        self.stop();
        self.worker.take()
    }

    fn stop(&self) {
        let (lock, wake) = &*self.shared;
        let mut slot = lock.lock().unwrap();
        Self::revoke(&mut slot);
        slot.stop = true;
        wake.notify_one();
    }
}

impl Drop for Picker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Dispatch filesystem operations on the picker thread.
///
/// What a connection that drops has cut off begins again when the server is
/// back.
pub(crate) fn read(request: &Request, cancel: &Cancellation) -> io::Result<Outcome> {
    loop {
        let at = request.place.at(cancel)?;
        let result = read_there(&at, request);
        // What is wrong with a path that is typed is not an error here.
        let is_whole = !matches!(result, Err(_) | Ok(Outcome::Draft { .. }));
        if is_whole || !at.is_gone() {
            return result;
        }
    }
}

fn read_there(at: &At, request: &Request) -> io::Result<Outcome> {
    let opens = match &request.operation {
        Operation::LogIn(_) => true,
        Operation::Activate(_, mode) | Operation::Inspect { mode, .. } => *mode == Mode::Open,
        _ => false,
    };
    match read_at(at, request)? {
        // The window opens it without asking the server once more. Until then
        // the dialog is there, and takes what the user does.
        Outcome::File(path) if at.is_remote() && opens => {
            let leads_to = at.resolve(&path)?;
            Ok(Outcome::Remote(path, leads_to))
        }
        outcome => Ok(outcome),
    }
}

fn read_at(at: &At, request: &Request) -> io::Result<Outcome> {
    // Whoever goes into a folder sees it as it is now.
    let is_look = matches!(
        request.operation,
        Operation::Browse { enter: false, .. }
            | Operation::Inspect {
                purpose: Inspect::Preview | Inspect::Complete(_),
                ..
            }
    );
    if !is_look {
        request.place.forget();
    }
    let first = |folder: &Path| {
        Ok(Outcome::Page {
            page: list(at, folder, &Browse::First, None)?,
            enter: true,
        })
    };
    match &request.operation {
        Operation::LogIn(Goal::Files) => Ok(Outcome::LoggedIn),
        Operation::LogIn(Goal::Open(path)) => match at.kind(path)? {
            Kind::File => Ok(Outcome::File(path.clone())),
            Kind::Folder => folder(at, path).map(Outcome::Folder),
            Kind::Other => Err(io::Error::other(Error::UnsupportedType.to_string())),
        },
        Operation::LogIn(Goal::Folder(path)) if path.as_os_str().is_empty() => {
            folder(at, &at.home()?).map(Outcome::Folder)
        }
        Operation::LogIn(Goal::Folder(path)) => {
            // The server's own reason, for a folder that is not there.
            let path = crate::recovery::catalog::folder::normalize_root(path, Path::new("/"));
            match at.kind(&path)? {
                Kind::Folder => folder(at, &path).map(Outcome::Folder),
                _ => Err(io::Error::other("Not a folder")),
            }
        }
        Operation::Browse {
            directory,
            page,
            prefix,
            enter,
        } => {
            let home;
            let directory = if directory.as_os_str().is_empty() {
                home = at.home()?;
                &home
            } else {
                directory
            };
            Ok(Outcome::Page {
                page: list(at, directory, page, prefix.as_deref())?,
                enter: *enter,
            })
        }
        Operation::Inspect {
            base,
            draft,
            mode,
            purpose,
        } => path::inspect(at, base, draft, *mode, *purpose),
        Operation::Parent(directory) => first(&at.parent(directory)?),
        Operation::Folder(path) => folder(at, path).map(Outcome::Folder),
        Operation::Activate(path, mode) => {
            let kind = at.kind(path).map_err(|error| {
                if mode.destination() && at.find(path).is_ok() {
                    io::Error::other(EXISTS)
                } else {
                    error
                }
            })?;
            match kind {
                Kind::Folder => first(path),
                _ if mode.destination() => Err(io::Error::other(EXISTS)),
                Kind::File => Ok(Outcome::File(path.clone())),
                Kind::Other => Err(io::Error::other(NOT_A_FILE)),
            }
        }
    }
}

/// The folder that a session for `path` will have, which is one that can be
/// listed.
///
/// `.` and `..` are resolved in the text, as the session stores it, so a
/// `link/..` that means another folder there cannot pass here and fail later.
fn folder(at: &At, path: &Path) -> io::Result<PathBuf> {
    let path = crate::recovery::catalog::folder::normalize_root(path, Path::new("/"));
    let not_folder = || {
        let name = path.file_name().unwrap_or(path.as_os_str());
        io::Error::other(format!("{} is not a folder", name.to_string_lossy()))
    };
    match at.kind(&path) {
        Ok(Kind::Folder) => {}
        Ok(_) => return Err(not_folder()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(not_folder()),
        Err(error) => return Err(error),
    }
    at.can_open(&path)?;
    Ok(path)
}

const EXISTS: &str = "Destination exists. Enter a new name";
const NOT_A_FILE: &str = "Choose a regular file or a directory";

/// Scan with at most 128 retained names, using a boundary to reach any page.
fn list(at: &At, path: &Path, browse: &Browse, prefix: Option<&str>) -> io::Result<Page> {
    scan(at, path, browse, prefix, |_, _| {})
}

/// Scan matching entries and optionally observe every match, including off-page
/// names, with the means to say whether it can be opened.
fn scan(
    at: &At,
    path: &Path,
    browse: &Browse,
    prefix: Option<&str>,
    mut observe: impl FnMut(&Entry, &dyn Fn() -> bool),
) -> io::Result<Page> {
    let mut names = BTreeSet::new();
    let mut previous = false;
    let mut next = false;
    let backwards = matches!(browse, Browse::Previous(_));
    let is_wanted = |name: &OsStr| {
        prefix.is_none_or(|prefix| name.to_str().is_some_and(|name| name.starts_with(prefix)))
    };
    let mut add = |names: &mut BTreeSet<Entry>, item: Entry| {
        names.insert(item);
        if names.len() > PAGE_SIZE {
            if backwards {
                names.pop_first();
                previous = true;
            } else {
                names.pop_last();
                next = true;
            }
        }
    };
    let (mut before, mut after) = (false, false);
    let cut = at.each(path, is_wanted, |item, can_open| {
        observe(&item, can_open);
        match browse {
            Browse::Next(anchor) if &item <= anchor => before = true,
            Browse::Previous(anchor) if &item >= anchor => after = true,
            Browse::At(anchor) if &item < anchor => before = true,
            _ => add(&mut names, item),
        }
    })?;
    if let Browse::At(anchor) = browse
        && !names.contains(anchor)
    {
        if cut.is_none() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "Entry disappeared"));
        }
        // It is one of those that were not read.
        add(&mut names, anchor.clone());
    }
    if names.is_empty() && !matches!(browse, Browse::First) {
        return Err(io::Error::other(
            "Directory changed; this page is empty. Go up or enter a path to refresh.",
        ));
    }
    Ok(Page {
        directory: path.to_owned(),
        entries: names.into_iter().collect(),
        previous: previous || before,
        next: next || after,
        prefix: prefix.map(str::to_owned),
        cut,
    })
}

/// View state retained when navigation or path activation fails.
#[derive(Clone, Debug)]
pub(crate) struct Dialog {
    pub mode: Mode,
    pub place: Place,
    pub base: PathBuf,
    pub directory: PathBuf,
    pub page: Option<Page>,
    pub highlight: usize,
    /// First visible row, retained while the selection stays within the viewport.
    pub top: usize,
    pub field: Field,
    pub loading: bool,
    /// The rows wait for another folder, and none can be picked meanwhile.
    pub reading: bool,
    pub generation: u64,
    /// Component colors for the current field text, possibly partial while a check is pending.
    pub paint: Vec<Segment>,
    pub field_target: bool,
    pub deferred: Option<Result<Outcome, String>>,
    pub revision: u64,
    click: Option<Click>,
}

/// A completed click belongs to one row of one rendered listing.
#[derive(Clone, Debug)]
struct Click {
    row: usize,
    y: u16,
    revision: u64,
    at: Instant,
}

impl Dialog {
    /// A dialog for a directory of this computer.
    #[cfg(test)]
    pub fn new(directory: PathBuf, mode: Mode) -> Self {
        Self::on(Place::Here, directory, mode)
    }

    /// A dialog for `directory`, uncolored until its first listing arrives. No
    /// path stands for the home folder.
    pub fn on(place: Place, directory: PathBuf, mode: Mode) -> Self {
        let is_home = directory.as_os_str().is_empty() && place.hold().is_some();
        let field = if is_home {
            Field::empty(usize::MAX)
        } else {
            Field::from_path(&directory, true)
        };
        Self {
            mode,
            place,
            base: directory.clone(),
            field,
            directory,
            page: None,
            highlight: 0,
            top: 0,
            loading: false,
            reading: false,
            generation: 0,
            paint: Vec::new(),
            field_target: mode.destination(),
            deferred: None,
            revision: 0,
            click: None,
        }
    }

    /// Color a path the picker supplied from a listing: every component before
    /// the last names a directory that was just read.
    fn paint_supplied(&mut self, last: Tint) {
        self.paint = if self.field.native_only {
            Vec::new()
        } else {
            paint(&self.field.text, None, Some(last))
        };
    }

    /// Color the field from a finished check of its current text.
    pub fn paint_checked(&mut self, invalid: Option<&Range<usize>>, last: Option<Tint>) {
        self.paint = if self.field.native_only {
            Vec::new()
        } else {
            paint(&self.field.text, invalid, last)
        };
    }

    /// Apply one field edit. Colors of components wholly before the change
    /// stay valid; the rest wait for the next check.
    pub fn edit(&mut self, edit: FieldEdit) -> Result<bool, &'static str> {
        let before = self.field.text.clone();
        let changed = self.field.edit(edit)?;
        if changed {
            self.retain_paint(&before);
        }
        Ok(changed)
    }

    /// Keep segments whose text and meaning cannot have changed from `before`.
    fn retain_paint(&mut self, before: &str) {
        if self.field.native_only {
            self.paint.clear();
            return;
        }
        let after = self.field.text.as_str();
        let common = before
            .char_indices()
            .zip(after.chars())
            .find(|((_, old), new)| old != new)
            .map_or(before.len().min(after.len()), |((at, _), _)| at);
        self.paint.retain(|segment| {
            segment.range.end < common
                || (segment.range.end == common
                    && segment.tint == Tint::Directory
                    && after.as_bytes().get(common) == Some(&b'/'))
        });
    }

    /// The directory a click at byte `offset` of the field browses to, if it
    /// lands on a directory component or on the root `/` of an absolute path.
    pub fn segment_target(&self, offset: usize) -> Option<PathBuf> {
        if self.field.native_only {
            return None;
        }
        let text = &self.field.text;
        if offset == 0 && text.starts_with('/') {
            return Some(PathBuf::from("/"));
        }
        let segment = self
            .paint
            .iter()
            .find(|segment| segment.tint == Tint::Directory && segment.range.contains(&offset))?;
        path::resolve(&self.place, &self.base, text, segment.range.end)
    }

    /// The page on screen.
    fn shown(&self) -> Option<&Page> {
        self.page.as_ref().filter(|_| !self.reading)
    }

    pub fn row(&self, index: usize) -> Option<&Entry> {
        self.shown()?.entries.get(index)
    }

    pub fn count(&self) -> usize {
        self.shown().map_or(0, |page| page.entries.len())
    }

    /// How many entries were read of a folder on a server that has more.
    pub fn cut(&self) -> Option<usize> {
        self.shown()?.cut
    }

    /// An answer has arrived: whichever it is, the rows are those of the last
    /// page again.
    pub fn answered(&mut self) {
        self.loading = false;
        if std::mem::take(&mut self.reading) {
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// The server that the dialog lists.
    pub fn remote(&self) -> Option<&Remote> {
        self.place.remote()
    }

    /// Whether carrying this out goes to another folder.
    pub fn leaves(&self, operation: &Operation) -> bool {
        match operation {
            Operation::Browse { enter, .. } => *enter,
            Operation::Parent(_) => true,
            // The row says whether it is a folder.
            Operation::Activate(..) => self.row(self.highlight).is_some_and(|row| !row.file),
            Operation::LogIn(_) | Operation::Inspect { .. } | Operation::Folder(_) => false,
        }
    }

    /// Reveal keyboard selection without moving rows after an in-viewport mouse click.
    pub fn list_start(&self, rows: u16) -> usize {
        self.top.min(self.highlight).max(
            self.highlight
                .saturating_sub(rows.saturating_sub(1) as usize),
        )
    }

    /// Select a current row. Return true when a second complete click activates it.
    pub fn click(&mut self, row: usize, y: u16, now: Instant) -> bool {
        if self.row(row).is_none() {
            return false;
        }
        if self.click.take().is_some_and(|first| {
            first.row == row
                && first.y == y
                && first.revision == self.revision
                && now.duration_since(first.at) <= CLICK_INTERVAL
        }) {
            return true;
        }
        self.highlight = row;
        self.click = Some(Click {
            row,
            y,
            revision: self.revision,
            at: now,
        });
        false
    }

    /// Discard click history when another input changes selection or pointer geometry.
    pub fn reset_click(&mut self) {
        self.click = None;
    }

    /// A press on a different visible row interrupts a double click in progress.
    pub fn press(&mut self, row: usize, y: u16) {
        if self
            .click
            .as_ref()
            .is_some_and(|click| click.row != row || click.y != y)
        {
            self.reset_click();
        }
    }

    pub fn scroll(&mut self, delta: isize) {
        self.highlight = self
            .highlight
            .saturating_add_signed(delta)
            .min(self.count().saturating_sub(1));
    }

    pub fn selected_path(&self) -> Option<PathBuf> {
        Some(self.directory.join(&self.row(self.highlight)?.name))
    }

    /// The folder Open Folder targets: a typed path when the Path field holds
    /// the user's own text, else the highlighted folder, else the directory
    /// being browsed. A typed relative path is resolved from the field's
    /// base, as its preview was, not from the folder the preview lists. A
    /// typed path is checked by the worker, which reports a path that is not
    /// a folder.
    pub fn folder_target(&self) -> PathBuf {
        if self.field_target && !self.field.native_only && !self.field.text.is_empty() {
            let text = &self.field.text;
            if let Some(path) = path::resolve(&self.place, &self.base, text, text.len()) {
                return path;
            }
        }
        match self.row(self.highlight) {
            Some(row) if !row.file => self.directory.join(&row.name),
            _ => self.directory.clone(),
        }
    }

    /// Keep native identity even when the selected row cannot be edited as UTF-8.
    pub fn mirror_row(&mut self) {
        if let Some(row) = self.row(self.highlight) {
            let file = row.file;
            self.field = Field::from_path(&self.directory.join(&row.name), !file);
            self.paint_supplied(match (file, self.mode.destination()) {
                (false, _) => Tint::Directory,
                (true, false) => Tint::File,
                (true, true) => Tint::Invalid,
            });
        }
        self.field_target = false;
    }

    pub fn parent(&self) -> Option<PathBuf> {
        self.directory.parent().map(Path::to_owned)
    }

    pub fn page_request(&self, backwards: bool) -> Option<Browse> {
        let page = self.shown()?;
        if backwards && page.previous {
            page.entries.first().cloned().map(Browse::Previous)
        } else if !backwards && page.next {
            page.entries.last().cloned().map(Browse::Next)
        } else {
            None
        }
    }

    pub fn accept(&mut self, page: Page, enter: bool) {
        self.reset_click();
        if enter {
            self.base.clone_from(&page.directory);
            self.field = Field::from_path(&page.directory, true);
            self.paint_supplied(Tint::Directory);
        }
        self.directory.clone_from(&page.directory);
        self.highlight = 0;
        self.page = Some(page);
        self.top = 0;
        self.revision = self.revision.wrapping_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// The clock, hit row, and listing all have to agree before a second click opens anything.
    #[test]
    fn double_click_requires_current_same_row_and_bounded_interval() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), "a").unwrap();
        fs::write(dir.path().join("b"), "b").unwrap();
        let page = || {
            list(
                &At::here(&Cancellation::default()),
                dir.path(),
                &Browse::First,
                None,
            )
            .unwrap()
        };
        let mut dialog = Dialog::new(dir.path().to_path_buf(), Mode::Open);
        dialog.accept(page(), true);
        let start = Instant::now();
        assert!(!dialog.click(0, 3, start));
        let late = start + CLICK_INTERVAL + std::time::Duration::from_millis(1);
        assert!(!dialog.click(0, 3, late));
        dialog.press(1, 4);
        assert!(!dialog.click(0, 3, late));
        assert!(dialog.click(0, 3, late));
        dialog.accept(page(), true);
        assert!(
            !dialog.click(0, 3, late),
            "trailing click opened the next listing"
        );
        dialog.reset_click();
        assert!(!dialog.click(0, 3, late), "stale input armed another click");
    }

    /// Supplied paths are colored from the listing at once; an edit keeps only
    /// the colors of components it cannot have changed.
    #[test]
    fn supplied_paths_are_painted_and_edits_keep_earlier_segments() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("file.txt"), "").unwrap();
        let root = dir.path().to_str().unwrap().to_owned();
        let tints = |dialog: &Dialog| {
            dialog
                .paint
                .iter()
                .map(|segment| {
                    (
                        dialog.field.text[segment.range.clone()].to_owned(),
                        segment.tint,
                    )
                })
                .collect::<Vec<_>>()
        };
        let page = || {
            list(
                &At::here(&Cancellation::default()),
                dir.path(),
                &Browse::First,
                None,
            )
            .unwrap()
        };
        for (mode, file) in [(Mode::Open, Tint::File), (Mode::Save, Tint::Invalid)] {
            let mut dialog = Dialog::new(dir.path().to_path_buf(), mode);
            assert!(dialog.paint.is_empty(), "the start directory is unread");
            dialog.accept(page(), true);
            assert!(
                tints(&dialog)
                    .iter()
                    .all(|(_, tint)| *tint == Tint::Directory)
            );
            assert_eq!(
                tints(&dialog).len(),
                root.split('/').filter(|part| !part.is_empty()).count()
            );
            dialog.mirror_row();
            assert_eq!(
                tints(&dialog).last().unwrap(),
                &("sub".into(), Tint::Directory)
            );
            dialog.highlight = 1;
            dialog.mirror_row();
            assert_eq!(tints(&dialog).last().unwrap(), &("file.txt".into(), file));
        }
        let mut dialog = Dialog::new(dir.path().to_path_buf(), Mode::Open);
        dialog.accept(page(), true);
        let before = tints(&dialog).len();
        dialog.edit(FieldEdit::Text("su".into())).unwrap();
        assert_eq!(tints(&dialog).len(), before, "appending kept the parents");
        dialog.paint_checked(None, None);
        dialog.edit(FieldEdit::Text("b".into())).unwrap();
        dialog.paint_checked(None, Some(Tint::Directory));
        assert_eq!(
            tints(&dialog).last().unwrap(),
            &("sub".into(), Tint::Directory)
        );
        dialog.edit(FieldEdit::Text("/".into())).unwrap();
        assert_eq!(
            tints(&dialog).last().unwrap(),
            &("sub".into(), Tint::Directory)
        );
        dialog.edit(FieldEdit::Backspace).unwrap();
        dialog.edit(FieldEdit::Backspace).unwrap();
        assert_eq!(
            tints(&dialog).len(),
            before,
            "the edited component lost its color"
        );
        dialog.edit(FieldEdit::Home).unwrap();
        dialog.edit(FieldEdit::Text("x".into())).unwrap();
        assert!(
            dialog.paint.is_empty(),
            "an edit at the start drops every color"
        );
    }

    /// Clicking a directory component browses it; other text does not.
    #[test]
    fn segment_target_browses_only_directory_components() {
        let base = PathBuf::from("/base");
        let mut dialog = Dialog::new(base.clone(), Mode::Open);
        dialog.field = Field::from_path(Path::new("/base/one/report.txt"), false);
        dialog.paint_checked(None, Some(Tint::File));
        assert_eq!(dialog.segment_target(0), Some(PathBuf::from("/")));
        assert_eq!(dialog.segment_target(1), Some(PathBuf::from("/base")));
        assert_eq!(dialog.segment_target(4), Some(PathBuf::from("/base")));
        assert_eq!(dialog.segment_target(5), None, "separator");
        assert_eq!(dialog.segment_target(7), Some(PathBuf::from("/base/one")));
        assert_eq!(dialog.segment_target(12), None, "file");
        dialog.field = Field::from_path(Path::new("one/bogus/x"), false);
        dialog.paint_checked(Some(&(4..9)), None);
        assert_eq!(dialog.segment_target(1), Some(base.join("one")));
        assert_eq!(dialog.segment_target(5), None, "invalid");
        assert_eq!(dialog.segment_target(0), Some(base.join("one")));
    }
    use std::{
        os::unix::fs::symlink,
        sync::mpsc,
        time::{Duration, Instant},
    };

    /// Keyset pages traverse all entries and classify symlink directories by target.
    #[test]
    fn native_directory_pages_and_vanishing_entries() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path();
        fs::create_dir(directory.join("z-dir")).unwrap();
        symlink(directory.join("z-dir"), directory.join("a-link")).unwrap();
        for n in 0..260 {
            fs::write(directory.join(format!("f-{n:03}")), "").unwrap();
        }
        fs::write(directory.join(".hidden\tfile"), "hidden").unwrap();
        symlink(directory.join("gone"), directory.join("zz-broken")).unwrap();
        nix::unistd::mkfifo(&directory.join("pipe"), nix::sys::stat::Mode::S_IRUSR).unwrap();
        let cancel = Cancellation::default();
        let at = &At::here(&cancel);
        let first = list(at, directory, &Browse::First, None).unwrap();
        assert_eq!(first.entries.len(), PAGE_SIZE);
        assert_eq!(first.entries[0].label(), "a-link/");
        assert_eq!(first.entries[1].label(), "z-dir/");
        assert!(!first.entries[2].label().contains('\t'));
        let second = list(
            at,
            directory,
            &Browse::Next(first.entries.last().unwrap().clone()),
            None,
        )
        .unwrap();
        assert!(second.previous && second.next);
        let previous = list(
            at,
            directory,
            &Browse::Previous(second.entries[0].clone()),
            None,
        )
        .unwrap();
        assert_eq!(previous.entries, first.entries);
        let boundary = Browse::Next(second.entries.last().unwrap().clone());
        let last = list(at, directory, &boundary, None).unwrap();
        assert!(last.previous && !last.next);
        assert_eq!(
            first.entries.len() + second.entries.len() + last.entries.len(),
            265
        );
        for item in &last.entries {
            fs::remove_file(directory.join(&item.name)).unwrap();
        }
        assert!(list(at, directory, &boundary, None).is_err());
        for name in ["pipe", "zz-broken", "gone"] {
            let request = Request {
                generation: 1,
                place: Place::Here,
                operation: Operation::Activate(directory.join(name), Mode::Open),
            };
            assert!(read(&request, &cancel).is_err());
        }
        let request = Request {
            generation: 1,
            place: Place::Here,
            operation: Operation::Activate(directory.join("a-link"), Mode::Open),
        };
        assert!(
            matches!(read(&request, &cancel), Ok(Outcome::Page { page, enter: true }) if page.directory == directory.join("a-link"))
        );
    }

    /// A newer request replaces queued I/O and revokes a reply even inside a blocked read.
    #[test]
    fn blocked_listing_cancellation_and_replacement() {
        let (started, reached) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let picker = Picker::with_reader(move |request, cancel| {
            started.send(request.generation).unwrap();
            if request.generation == 1 {
                gate.recv_timeout(crate::test_support::timeout()).unwrap();
                assert!(cancel.is_cancelled());
            }
            if request.generation == 3 {
                gate.recv_timeout(crate::test_support::timeout()).unwrap();
            }
            let Operation::Activate(path, _) = &request.operation else {
                unreachable!()
            };
            Ok(Outcome::File(path.clone()))
        })
        .unwrap();
        let request = |generation| Request {
            generation,
            place: Place::Here,
            operation: Operation::Activate(format!("request-{generation}").into(), Mode::Open),
        };
        picker.request(request(1));
        assert_eq!(
            reached
                .recv_timeout(crate::test_support::timeout())
                .unwrap(),
            1
        );
        picker.request(request(2));
        picker.cancel();
        picker.request(request(3));
        release.send(()).unwrap();
        assert_eq!(
            reached
                .recv_timeout(crate::test_support::timeout())
                .unwrap(),
            3
        );
        assert!(picker.poll().is_none(), "revoked request published a reply");
        release.send(()).unwrap();
        let deadline = crate::test_support::deadline();
        loop {
            if let Some(reply) = picker.poll() {
                assert_eq!(reply.generation, 3);
                assert!(
                    matches!(reply.result, Ok(Outcome::File(path)) if path == Path::new("request-3"))
                );
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        picker.shutdown().unwrap().join().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn native_non_utf8_names_are_openable_from_listing() {
        use std::os::unix::ffi::OsStringExt;
        let temp = tempfile::tempdir().unwrap();
        let name = OsString::from_vec(b"native-\xff".to_vec());
        let path = temp.path().join(&name);
        fs::write(&path, "native text").unwrap();
        let cancel = Cancellation::default();
        let listing = list(&At::here(&cancel), temp.path(), &Browse::First, None).unwrap();
        assert_eq!(listing.entries[0].name, name);
        let mut dialog = Dialog::new(temp.path().to_path_buf(), Mode::Open);
        dialog.accept(listing, true);
        dialog.mirror_row();
        assert!(dialog.field.native_only);
        assert_eq!(dialog.selected_path().as_deref(), Some(path.as_path()));
        let request = Request {
            generation: 1,
            place: Place::Here,
            operation: Operation::Activate(dialog.selected_path().unwrap(), Mode::Open),
        };
        assert!(matches!(read(&request, &cancel), Ok(Outcome::File(selected)) if selected == path));
    }
    /// Open Folder accepts a listable folder and names anything else.
    #[test]
    fn folder_operation_accepts_only_folders() {
        let fixture = tempfile::tempdir().unwrap();
        let file = fixture.path().join("notes.txt");
        fs::write(&file, "").unwrap();
        let check = |path: PathBuf| {
            read(
                &Request {
                    generation: 1,
                    place: Place::Here,
                    operation: Operation::Folder(path),
                },
                &Cancellation::default(),
            )
        };
        assert!(
            matches!(check(fixture.path().into()), Ok(Outcome::Folder(path)) if path == fixture.path())
        );
        for (path, name) in [(file, "notes.txt"), (fixture.path().join("gone"), "gone")] {
            let error = check(path).unwrap_err().to_string();
            assert_eq!(error, format!("{name} is not a folder"));
        }
    }
    /// The Up button's request lists the parent and enters it.
    #[test]
    fn parent_operation_lists_and_enters_the_parent() {
        let fixture = tempfile::tempdir().unwrap();
        fs::create_dir(fixture.path().join("child")).unwrap();
        fs::write(fixture.path().join("sibling.txt"), "").unwrap();
        let reply = read(
            &Request {
                generation: 1,
                place: Place::Here,
                operation: Operation::Parent(fixture.path().join("child")),
            },
            &Cancellation::default(),
        );
        let Ok(Outcome::Page { page, enter: true }) = reply else {
            panic!("expected the parent's page: {reply:?}");
        };
        assert_eq!(page.directory, fixture.path());
        let names: Vec<_> = page
            .entries
            .iter()
            .map(|entry| entry.name.clone())
            .collect();
        assert!(names.contains(&"sibling.txt".into()), "{names:?}");
        assert!(names.contains(&"child".into()), "{names:?}");
    }
}
