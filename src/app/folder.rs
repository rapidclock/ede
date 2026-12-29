//! The folder session side panel: per-window state, keyboard and pointer
//! handling, Folder Options, and saving the panel state back to the catalog.
//!
//! A window attached to a folder session owns one [`Panel`]. It starts from
//! the session's saved [`FolderPanel`] and from then on is this window's own:
//! another window on the same session keeps an independent panel. Changes
//! are written back debounced ([`SAVE_DELAY`]), when the window switches
//! session, and at Quit. The last write wins.
//!
//! The folder can be on a server. Its panel is the same, and lists the server
//! over the connection of the session ([`There`]). This thread asks a server
//! nothing: what the panel knows of it comes from the listings.
//!
//! Geometry lives in the layout ([`geometry`]); the panel only records what
//! the user chose (width, collapsed, options, expanded folders) and the
//! window-local selection and scroll position.

use super::{AppState, Intent, Modal};
use crate::{
    command::{Command, Movement},
    document::Cancellation,
    editor::{
        Action, TabId, refused_without_connection,
        shared::{
            DeleteReply, DeleteRequest, EntryKind, EntryRequest, MOVED, ROOT_NOT_DELETED,
            ServerAnswer, SessionRow, deleted_message, holds_root,
        },
    },
    recovery::{
        Id,
        catalog::{FolderPanel, folder},
    },
    ssh::{
        address::Server,
        connections::{Away, Connections, Hold, State},
        schedule::Cause,
    },
    status::{Severity, StatusMessage},
    ui::{Control, LayoutSnapshot},
};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Where `entry` of this computer really is when a followed link puts it
/// outside `root`: its folder with links resolved, joined with its name.
/// `None` inside the root, or when it cannot be resolved. A link itself is not
/// followed.
pub(crate) fn outside_root(entry: &Path, root: &Path) -> Option<PathBuf> {
    let real = std::fs::canonicalize(entry.parent()?)
        .ok()?
        .join(entry.file_name()?);
    let root = std::fs::canonicalize(root).ok()?;
    (!real.starts_with(&root)).then_some(real)
}

/// The warning for New or Rename acting on `real`, outside the folder.
fn outside_warning(verb: &str, root: &Path, real: &Path) -> StatusMessage {
    StatusMessage::new(
        Severity::Warning,
        &format!(
            "{verb} outside {}: {}",
            folder::base_name(root),
            real.display()
        ),
    )
}

pub(crate) mod delete;
pub(crate) mod name;
mod remote;
pub(crate) mod tree;
use name::NameField;
use tree::{Draft, Kind, Lister, Mark, Reply, RowKind, Tree};

/// How long the panel state must stay unchanged before it is saved.
pub(crate) const SAVE_DELAY: Duration = Duration::from_secs(1);
/// The narrowest panel, in columns.
pub(crate) const MIN_WIDTH: u16 = 12;
/// The widest default panel, in columns.
pub(crate) const DEFAULT_WIDTH: u16 = 30;
/// Below this many document columns the panel is hidden for display.
pub(crate) const MIN_DOCUMENT: u16 = 20;
/// Columns between an open panel and the document: the divider and one
/// blank column, so text does not run into the divider.
pub(crate) const GUTTER: u16 = 2;
/// Cells a tree row keeps after its indentation: the indicator, a gap and
/// two label cells (a clipped name shows its first cell and `…`).
const ROW_MIN_CELLS: usize = 4;

/// The indentation, in cells, of a tree row at `depth` in a tree `width`
/// cells wide: two cells per level, stopping short of the last
/// [`ROW_MIN_CELLS`] so a deep row keeps its indicator and part of its name.
/// Rendering and mouse hit-testing both use it.
pub(crate) fn row_indent(depth: usize, width: u16) -> u16 {
    let width = usize::from(width);
    (2 * depth).min(width.saturating_sub(ROW_MIN_CELLS)) as u16
}

/// Columns Alt+Left and Alt+Right change the width by.
const WIDTH_STEP: u16 = 2;
/// Rows the mouse wheel scrolls the tree by.
const WHEEL_ROWS: usize = 3;
/// Message for folder commands outside a folder session.
pub(crate) const NOT_FOLDER: &str = "Not a folder session.";
/// Shown when a panel change is asked for while a deletion runs.
pub(crate) const WAIT_FOR_DELETE: &str = "Wait for the delete to finish.";
/// How often expanded folders are checked for outside changes; each folder
/// is checked at most this often.
pub(crate) const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Folders shown within this long are still checked after scrolling away.
pub(crate) const SEEN_WINDOW: Duration = Duration::from_secs(60);
/// The most folders one check reads.
pub(crate) const POLL_LIMIT: usize = 200;
/// The same for folders of a server: how often, and how many. Only those on
/// screen are checked there.
const POLL_INTERVAL_THERE: Duration = Duration::from_secs(5);
const POLL_LIMIT_THERE: usize = 64;
/// How long the user waits for a server's answer to something new or a rename
/// before ede says that it waits.
const WAIT_TOLD: Duration = Duration::from_millis(500);
/// The most finished listings one tick applies (see [`Panel::poll`]).
pub(crate) const REPLY_LIMIT: usize = 64;

/// A folder a poll may check, with the keys that order the candidates
/// (see `Panel::checks_due`).
struct Due {
    /// False only for the root, which goes first.
    nested: bool,
    /// When it was last checked; never-checked folders sort first.
    checked: Option<Duration>,
    /// When it was last on screen; more recent goes first.
    seen: Duration,
    folder: PathBuf,
    /// Its listing's stamp, or `None` to list a failed folder again.
    stamp: Option<tree::Stamp>,
}

/// The panel's place in a terminal `width` columns wide.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Geometry {
    /// The panel is `width` columns, followed by a one-column divider.
    Open(u16),
    /// The one-column strip, then a blank column before the document; a
    /// `›` tab across both at the middle row reopens the panel.
    Collapsed,
    /// The terminal is too narrow; the saved state is unchanged.
    Hidden,
}

/// Where the panel goes in a terminal `columns` wide.
///
/// The width starts at `min(30, columns / 4)`, is at least 12, and leaves the
/// document at least half the columns. If the document would still be
/// narrower than 20 columns the panel is hidden. (With ede's 40-column
/// minimum the half-width rule keeps the document at 20 or more, so the
/// hidden case only guards smaller geometry.)
pub(crate) fn geometry(columns: u16, width: u16, collapsed: bool) -> Geometry {
    if collapsed {
        return if columns >= MIN_DOCUMENT + 2 {
            Geometry::Collapsed
        } else {
            Geometry::Hidden
        };
    }
    let chosen = if width == 0 {
        DEFAULT_WIDTH.min(columns / 4)
    } else {
        width
    };
    let widest = (columns - columns.div_ceil(2)).saturating_sub(GUTTER);
    let width = chosen.min(widest).max(MIN_WIDTH);
    if columns.saturating_sub(width + GUTTER) < MIN_DOCUMENT {
        Geometry::Hidden
    } else {
        Geometry::Open(width)
    }
}

/// The side panel's context menu, opened by right-click or Shift+F10.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Menu {
    /// The entry it acts on (root-relative) and its kind, or `None` for the
    /// root (a right-click on empty space).
    pub(crate) target: Option<(PathBuf, Kind)>,
    /// The cell its top-left corner is wanted at; the layout fits it on screen.
    pub(crate) anchor: (u16, u16),
    /// The entry is the opened folder under another spelling, or a folder
    /// holding it (listed below a link that leads above the root).
    pub(crate) holds_root: bool,
}

impl Menu {
    /// Whether item `index` ([`Control::FolderMenuItem`] order) can be chosen.
    /// Rename and Delete need an entry: the root cannot be renamed or
    /// deleted, under any spelling.
    pub(crate) fn enabled(&self, index: u8) -> bool {
        match index {
            0 | 1 | 4 => true,
            2 | 3 => self.target.is_some() && !self.holds_root,
            _ => false,
        }
    }
}

/// Context menu items: New File, New Folder, Rename, Delete, Refresh.
pub(crate) const MENU_ITEMS: u8 = 5;

/// An inline name being typed for New File, New Folder or Rename.
#[derive(Clone, Debug)]
pub(crate) struct Edit {
    /// Where the field is in the tree.
    pub(crate) draft: Draft,
    pub(crate) field: NameField,
    /// The message under the field, if the last attempt failed.
    pub(crate) error: Option<String>,
    /// The request sent to the editor, while its answer is outstanding.
    request: Option<u64>,
    /// The warning shown in the status line while the name is edited, when
    /// the entry is reached through a link to a folder outside the root.
    pub(crate) warning: Option<StatusMessage>,
    /// Where the entry's folder resolved when the field opened (or was last
    /// reviewed). A link in its path that changes meanwhile is caught at
    /// Enter, and again by the editor, so nothing changes in a place the
    /// warning did not name.
    location: Option<PathBuf>,
}

/// What a sent create or rename request does to the tree when it succeeds.
#[derive(Clone, Debug)]
enum Sent {
    New { directory: bool },
    Rename { from: PathBuf },
}

/// Panel saves that outlive their panel.
///
/// A panel's unsaved state is saved when the window leaves its session, and
/// by then the panel is gone. If the busy editor queue refuses that save,
/// the state waits here and is offered again after [`SAVE_DELAY`], for the
/// session it belongs to. The saves offered by the last tick are remembered
/// so a refusal can put them back.
#[derive(Default)]
pub(crate) struct PartingSaves {
    /// States of panels that were left, not yet accepted by the editor.
    waiting: Vec<(crate::recovery::Id, FolderPanel)>,
    /// When `waiting` is offered next.
    due: Duration,
    /// The parting saves the last tick offered, at `offered_at`.
    offered: Vec<(crate::recovery::Id, FolderPanel)>,
    offered_at: Duration,
    /// Whether the last tick also offered the attached panel's own save.
    offered_attached: bool,
}

/// A press on a row of the tree, which can be the first of a double-click.
struct Press {
    index: usize,
    /// What the row showed: a tree change that moves another entry under the
    /// pointer does not complete a double-click.
    entry: Option<PathBuf>,
    /// The line on screen.
    line: u16,
    at: Instant,
    /// It also closed the name field, and the rows can have moved.
    ends_name: bool,
}

/// The server that has the opened folder of a panel.
struct There {
    server: Server,
    /// `None` when the window can use no servers, and while the session waits
    /// for the user to connect it.
    hold: Option<Hold>,
    standing: Standing,
    /// Whether it does.
    waits: bool,
}

fn waiting_for(server: &str) -> String {
    format!("Waiting for {server}…")
}

impl There {
    /// What stands in a folder that can be listed once the server is there.
    fn waiting(&self) -> Option<String> {
        let name = &self.server.name;
        match self.standing {
            // The page beside it says to what.
            _ if self.waits => Some("Not connected".into()),
            Standing::Connected => None,
            Standing::Waiting => Some(waiting_for(name)),
            Standing::NotConnected => Some(refused_without_connection(name)),
        }
    }
}

/// How the panel's server stands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Standing {
    Connected,
    /// A login goes on, or the connection was lost and ede tries to have it back.
    Waiting,
    /// Nobody has connected it, the login failed, or ede waits for the user
    /// before it tries again.
    NotConnected,
}

/// One window's side panel for the folder session it is attached to.
pub(crate) struct Panel {
    /// The folder session this panel belongs to.
    pub(crate) session: Id,
    /// The opened folder.
    pub(crate) root: PathBuf,
    /// The server that has it, when it is not on this computer.
    there: Option<There>,
    /// The header label: the folder's name. A server's folder is headed by
    /// the name of the session.
    pub(crate) name: String,
    pub(crate) tree: Tree,
    /// The chosen width, or 0 for the default.
    pub(crate) width: u16,
    pub(crate) collapsed: bool,
    pub(crate) show_buttons: bool,
    /// The selected row's entry path, kept across tree changes.
    selected: Option<PathBuf>,
    /// An entry to select as soon as it is shown (a new or renamed entry
    /// whose folder is being listed again). Given up when that listing
    /// arrives without it.
    wanted: Option<PathBuf>,
    /// The selected row's index.
    pub(crate) cursor: usize,
    /// The first visible row.
    pub(crate) top: usize,
    /// Tree rows the last layout showed.
    rows_shown: usize,
    lister: Lister,
    /// The state changed since the last save was scheduled.
    changed: bool,
    /// When the last change was seen; the save is due [`SAVE_DELAY`] later.
    changed_at: Option<Duration>,
    /// The state differs from what was last saved.
    unsaved: bool,
    /// The last row press, for double-click.
    click: Option<Press>,
    /// A divider drag is in progress.
    pub(crate) dragging: bool,
    /// The inline name field, while one is open.
    pub(crate) edit: Option<Edit>,
    /// The field went away under the user, and the tree has the keyboard now.
    /// Until the user does something in the tree, Space and the next Enter are
    /// the rest of the name.
    pub(crate) name_is_gone: bool,
    /// The last request id used, and the outstanding request. Ids go on
    /// from the window's previous panel (`AppState::folder_requests`), so
    /// a late answer to that panel's request never matches one of this
    /// panel's.
    requests: u64,
    sent: Option<(u64, Sent)>,
    /// When a tick first saw that request, as long as the user has not been
    /// told that ede waits for the server.
    sent_at: Option<Duration>,
    /// Whether the user has been told.
    is_wait_told: bool,
    /// Shift+F10 arrived while `sent` was outstanding: open the menu for the
    /// selection once the answer lands, instead of dropping the key.
    menu_after_entry: bool,
    /// The survey behind an open Delete confirmation.
    counter: Option<delete::Counter>,
    /// A running deletion: its request id, root-relative path and name.
    deleting: Option<(u64, PathBuf, String)>,
    /// When each folder (root-relative) was last on screen, for polling.
    seen: HashMap<PathBuf, Duration>,
    /// When each seen folder was last put in a check, so successive checks
    /// rotate through more folders than one check takes.
    checked: HashMap<PathBuf, Duration>,
    /// Link entries (root-relative) on screen at the last schedule; checks
    /// resolve them again, since a link's target can change without
    /// touching the folder holding it.
    visible_links: HashSet<PathBuf>,
    /// When the last check or root retry was sent.
    last_check: Option<Duration>,
    /// A check is with the lister.
    checking: bool,
    /// A listing of the missing root is with the lister.
    root_listing: bool,
    /// A message for the status line from the last change (an inline name
    /// field cancelled because its place vanished).
    notice: Option<String>,
    /// The selected entry whose link problem was last reported.
    announced: Option<PathBuf>,
    /// Folders an entry was created or renamed in here, with the number of
    /// the last listing request sent before that (see [`Lister::sent`]).
    /// An answer numbered at or below it may have been read before the
    /// change and is ignored; see [`Panel::relist_changed`].
    stale: HashMap<PathBuf, u64>,
    /// The number of the last listing request sent before the latest
    /// create or rename here: only a later one can show its result.
    changed_after: u64,
    /// The number of the request that each folder's listing answered. The
    /// folders of a server are listed side by side, so an older answer can
    /// come after a newer one.
    answered: HashMap<PathBuf, u64>,
}

/// The rows before listings were applied, to keep the selection and the
/// scroll position steady.
struct Before {
    /// Entry rows: their index and path.
    entries: Vec<(usize, PathBuf)>,
    cursor: usize,
    /// The selected row's distance from the top, when it was on screen.
    offset: Option<usize>,
    /// The first visible row and its entry, to keep the view where it was
    /// when the selection was scrolled out of it.
    top: (usize, Option<PathBuf>),
}

impl Panel {
    /// A panel for `row` if it is a folder session, starting from its saved
    /// state, with the root listing requested. A folder of a server is listed
    /// over one of the `connections`, as soon as that is there.
    pub(crate) fn new(row: &SessionRow, connections: Option<&Connections>) -> Option<Self> {
        let root = row.folder.clone()?;
        let there = row.server.clone().map(|server| There {
            hold: connections
                .filter(|_| !row.waits)
                .map(|connections| connections.hold(&server)),
            server,
            standing: Standing::NotConnected,
            waits: row.waits,
        });
        let saved = row.panel.clone().unwrap_or_default();
        let mut panel = Self {
            session: row.id,
            name: folder::base_name(&root),
            tree: Tree::new(&saved.expanded, saved.show_hidden),
            lister: match &there {
                Some(_) => Lister::on_server(root.clone()),
                None => Lister::new(root.clone()),
            },
            root,
            there,
            width: saved.width,
            collapsed: saved.collapsed,
            show_buttons: saved.show_buttons,
            selected: None,
            wanted: None,
            cursor: 0,
            top: 0,
            rows_shown: 0,
            changed: false,
            changed_at: None,
            unsaved: false,
            click: None,
            dragging: false,
            edit: None,
            name_is_gone: false,
            requests: 0,
            sent: None,
            sent_at: None,
            is_wait_told: false,
            menu_after_entry: false,
            counter: None,
            deleting: None,
            seen: HashMap::new(),
            checked: HashMap::new(),
            visible_links: HashSet::new(),
            last_check: None,
            checking: false,
            root_listing: false,
            notice: None,
            announced: None,
            stale: HashMap::new(),
            changed_after: 0,
            answered: HashMap::new(),
        };
        let waiting = panel.there.as_ref().and_then(There::waiting);
        panel.tree.set_waiting(waiting);
        panel.follow();
        panel.request_wanted();
        Some(panel)
    }

    /// Take in how the server of the folder stands. After every login all that
    /// is expanded is listed again. Returns whether anything is to be drawn.
    fn follow(&mut self) -> bool {
        let Some(there) = &mut self.there else {
            return false;
        };
        let state = there.hold.as_ref().map_or(State::New, Hold::state);
        let (standing, files) = match state {
            State::LoggedIn(files, _) => (Standing::Connected, Some(files)),
            State::LoggingIn | State::Away(Away::Reconnecting { .. }) => (Standing::Waiting, None),
            State::New | State::Down(_) | State::Away(_) => (Standing::NotConnected, None),
        };
        let changed = there.standing != standing;
        there.standing = standing;
        if changed {
            self.tree.set_waiting(there.waiting());
            // Where the user has scrolled to stays, also when the selected row
            // is not there.
            let top = self.top;
            self.reselect();
            self.top = top;
            self.clamp_top();
        }
        if self.lister.connect(files) {
            // The connection before took their answers with it.
            self.checking = false;
            self.root_listing = false;
            self.last_check = None;
            self.tree.forget_unanswered();
            for folder in self.tree.asked() {
                self.request(folder);
            }
        }
        changed
    }

    /// The user has connected the session.
    fn join(&mut self, connections: Option<&Connections>) {
        if let Some(there) = self.there.as_mut().filter(|there| there.waits) {
            there.waits = false;
            there.hold = connections.map(|connections| connections.hold(&there.server));
            self.tree.set_waiting(there.waiting());
        }
    }

    /// Whether the folder is on a server.
    pub(crate) fn is_on_server(&self) -> bool {
        self.there.is_some()
    }

    /// The server that has the folder.
    pub(crate) fn server(&self) -> Option<&Server> {
        Some(&self.there.as_ref()?.server)
    }

    /// What says that the folder's server is not connected, when it is not.
    fn not_connected(&self) -> Option<String> {
        let there = self.there.as_ref()?;
        (there.standing != Standing::Connected)
            .then(|| refused_without_connection(&there.server.name))
    }

    /// The server to connect before the panel can show anything.
    fn unconnected_server(&self) -> Option<&Server> {
        let there = self.there.as_ref()?;
        let is_empty = !self.tree.listed(Path::new(""));
        let is_unconnected = there.standing == Standing::NotConnected && !there.waits;
        (is_unconnected && is_empty).then_some(&there.server)
    }

    /// Where `entry` (root-relative) really is when a followed link puts it
    /// outside the opened folder. A link itself is not followed.
    fn outside(&self, entry: &Path) -> Option<PathBuf> {
        if self.there.is_none() {
            return outside_root(&self.root.join(entry), &self.root);
        }
        let real = self.tree.real_path(entry, true)?;
        let root = self.tree.real_path(Path::new(""), false)?;
        (!real.starts_with(root)).then_some(real)
    }

    /// What opens the file `path` (root-relative).
    fn open(&self, path: &Path) -> Option<Action> {
        let full = self.root.join(path);
        let Some(there) = &self.there else {
            return Some(Action::Open(full));
        };
        let leads_to = self.tree.real_path(path, false);
        let leads_to = leads_to.unwrap_or_else(|| full.clone());
        Some(Action::OpenOnServer(there.hold.clone()?, full, leads_to))
    }

    /// Where `folder` (root-relative) leads now, links followed.
    fn location(&self, folder: &Path) -> Option<PathBuf> {
        if self.there.is_none() {
            return std::fs::canonicalize(self.root.join(folder)).ok();
        }
        self.tree.real_path(folder, false)
    }

    /// Whether `entry` (root-relative) is the opened folder or one that holds
    /// it, under any spelling.
    fn holds_root(&self, entry: &Path) -> bool {
        if self.there.is_none() {
            return holds_root(&self.root.join(entry), &self.root);
        }
        let real = self.tree.real_path(entry, true);
        let root = self.tree.real_path(Path::new(""), false);
        entry.as_os_str().is_empty()
            || root.is_some_and(|root| real.is_some_and(|real| root.starts_with(real)))
    }

    /// The state to save.
    pub(crate) fn state(&self) -> FolderPanel {
        FolderPanel {
            width: self.width,
            collapsed: self.collapsed,
            show_hidden: self.tree.show_hidden(),
            show_buttons: self.show_buttons,
            expanded: self.tree.expanded(),
        }
    }

    /// Note a change to the saved state.
    fn touch(&mut self) {
        self.changed = true;
        self.unsaved = true;
    }

    fn request_wanted(&mut self) {
        for folder in self.tree.wanted() {
            self.request(folder);
        }
        self.reselect();
    }

    /// Have `folder` (root-relative) listed.
    fn request(&mut self, folder: PathBuf) {
        if let Err(folder) = self.lister.request(folder) {
            self.tree
                .apply_listing(folder, Err("Folder listing stopped".into()));
        }
    }

    /// Apply finished listings. Returns whether the rows changed.
    ///
    /// A listing may come from this panel's own change or from a check for
    /// outside changes. The selection stays on its entry, or moves to the
    /// nearest entry that survived; the selected row keeps its place on
    /// screen. An inline name field whose folder (or renamed entry)
    /// vanished is cancelled with a [`Panel::notice`].
    ///
    /// This runs on the input thread, so its work is bounded: at most
    /// [`REPLY_LIMIT`] replies are taken, however many are waiting (the
    /// rest follow on the next ticks, which come every few milliseconds),
    /// and the rows are rebuilt once for all of them rather than once per
    /// listing.
    pub(crate) fn poll(&mut self) -> bool {
        let mut listed = false;
        // The folder of the entry awaited for selection was listed.
        let mut awaited = false;
        for _ in 0..REPLY_LIMIT {
            let Some(reply) = self.lister.poll() else {
                break;
            };
            match reply {
                Reply::Checked => self.checking = false,
                Reply::Listed(request, folder, result) => {
                    if folder.as_os_str().is_empty() {
                        self.root_listing = false;
                    }
                    // Asked for before an entry was created or renamed in
                    // this folder: the listing asked for since replaces it.
                    if let Some(before) = self.stale.get(&folder) {
                        if request <= *before {
                            continue;
                        }
                        self.stale.remove(&folder);
                    }
                    let newest = self.answered.entry(folder.clone()).or_default();
                    if request < *newest {
                        continue;
                    }
                    *newest = request;
                    awaited |= request > self.changed_after
                        && self.wanted.as_deref().and_then(Path::parent) == Some(&*folder);
                    // A restored or shown folder that vanished leaves the
                    // saved state.
                    if self.tree.install(folder, result) {
                        self.touch();
                    }
                    listed = true;
                }
            }
        }
        // Nothing listed: an idle tick does no work proportional to rows.
        if !listed {
            return false;
        }
        // Installing a listing leaves the rows alone, so they still show
        // the tree as it was before this batch.
        let revision = self.tree.revision();
        let before = self.before();
        self.tree.rebuild();
        for parent in self.tree.take_relists() {
            self.relist(&parent);
        }
        let changed = self.tree.revision() != revision;
        if changed {
            self.settle(before);
        }
        // A new or renamed entry that a listing of its folder asked for
        // since does not show (removed outside meanwhile, or past the entry
        // limit) will not be selected: stop waiting, or the selection would
        // jump to that name whenever it appeared later.
        if awaited
            && self
                .wanted
                .as_deref()
                .is_some_and(|path| self.tree.index_of(path).is_none())
        {
            self.wanted = None;
        }
        changed
    }

    /// Note where the selection is before rows change.
    fn before(&self) -> Before {
        let entries = self
            .tree
            .rows()
            .iter()
            .enumerate()
            .filter_map(|(index, row)| row.path().map(|path| (index, path.to_path_buf())))
            .collect();
        Before {
            entries,
            cursor: self.cursor,
            offset: self
                .cursor
                .checked_sub(self.top)
                .filter(|offset| *offset < self.rows_shown.max(1)),
            top: (
                self.top,
                self.tree
                    .rows()
                    .get(self.top)
                    .and_then(|row| row.path().map(Path::to_path_buf)),
            ),
        }
    }

    /// After listings changed the rows: close a name field that lost its
    /// place, keep the selection on the nearest surviving entry, list what
    /// newly needs it, and keep the selected row's place on screen. A view
    /// scrolled away from the selection (with the wheel) stays on the rows
    /// it showed, unless an awaited new or renamed entry was just selected,
    /// which is scrolled into view.
    fn settle(&mut self, before: Before) {
        if let Some(edit) = &self.edit
            && edit.request.is_none()
        {
            let lost = match &edit.draft {
                _ if self.tree.root_error().is_some() => self.root_message(),
                Draft::New { folder, .. } => (!self.tree.has_entry(folder, true)).then(|| {
                    format!(
                        "{} no longer exists.",
                        tree::display_name(folder.file_name().unwrap_or_default())
                    )
                }),
                Draft::Rename(path) => (!self.tree.has_entry(path, false)).then(|| {
                    format!(
                        "{} no longer exists.",
                        tree::display_name(path.file_name().unwrap_or_default())
                    )
                }),
            };
            if let Some(message) = lost {
                self.edit = None;
                self.sync_draft();
                self.notice = Some(message);
            }
        }
        if self.edit.is_none()
            && self.wanted.is_none()
            && let Some(selected) = self.selected.clone()
            && self.tree.index_of(&selected).is_none()
            && !self.is_moving(&selected)
        {
            let present: HashSet<&Path> =
                self.tree.rows().iter().filter_map(|r| r.path()).collect();
            let position = before
                .entries
                .iter()
                .position(|(_, path)| *path == selected)
                .unwrap_or_else(|| {
                    before
                        .entries
                        .iter()
                        .position(|(index, _)| *index >= before.cursor)
                        .unwrap_or(before.entries.len())
                });
            let nearest = before.entries[position.min(before.entries.len())..]
                .iter()
                .chain(
                    before.entries[..position.min(before.entries.len())]
                        .iter()
                        .rev(),
                )
                .map(|(_, path)| path)
                .find(|path| present.contains(path.as_path()))
                .cloned();
            self.selected = nearest;
        }
        let awaited = self.wanted.is_some();
        self.request_wanted();
        let revealed = awaited && self.wanted.is_none();
        if let Some(offset) = before.offset {
            self.top = self.cursor.saturating_sub(offset);
            self.clamp_top();
        } else if !revealed {
            let (top, entry) = before.top;
            self.top = entry
                .and_then(|entry| self.tree.index_of(&entry))
                .unwrap_or(top);
            self.clamp_top();
        }
    }

    /// Whether the answer to this request is still to come.
    fn awaits(&self, id: u64) -> bool {
        self.sent.as_ref().is_some_and(|(sent, _)| *sent == id)
    }

    /// Whether `path` is, or is in, an entry that is being renamed. Its row can be
    /// gone before the answer is there: another listing came first.
    fn is_moving(&self, path: &Path) -> bool {
        matches!(&self.sent, Some((_, Sent::Rename { from })) if path.starts_with(from))
    }

    /// What the user is told once, when a server takes its time with something
    /// new or a rename.
    fn wait(&mut self, now: Duration) -> Option<String> {
        let there = self.there.as_ref()?;
        if self.sent.is_none() || self.is_wait_told {
            return None;
        }
        let since = *self.sent_at.get_or_insert(now);
        self.is_wait_told = now.saturating_sub(since) >= WAIT_TOLD;
        self.is_wait_told.then(|| waiting_for(&there.server.name))
    }

    /// Record which folders are on screen and, every [`POLL_INTERVAL`],
    /// send the lister a check of up to [`POLL_LIMIT`] listed, expanded
    /// folders seen within [`SEEN_WINDOW`] (see [`Panel::checks_due`] for
    /// the order). While the root is missing, list it again instead.
    ///
    /// A check of a server takes its time and costs others something, so
    /// there it is less often, and about what is on screen now.
    pub(crate) fn schedule(&mut self, now: Duration) {
        self.visible_links.clear();
        if !self.collapsed {
            let shown = self
                .tree
                .rows()
                .iter()
                .enumerate()
                .skip(self.top)
                .take(self.rows_shown);
            for (index, row) in shown {
                if let Some(folder) = self.tree.row_folder(index) {
                    self.seen.insert(folder, now);
                }
                if let RowKind::Entry { path, mark, .. } = &row.kind
                    && *mark != Mark::Plain
                {
                    self.visible_links.insert(path.clone());
                }
                if let RowKind::Entry {
                    path,
                    expanded: true,
                    ..
                } = &row.kind
                {
                    self.seen.insert(path.clone(), now);
                }
            }
        }
        let interval = match &self.there {
            // The root is always watched, so a vanished root is noticed.
            None => {
                self.seen.insert(PathBuf::new(), now);
                POLL_INTERVAL
            }
            Some(there) if there.standing == Standing::Connected && !self.collapsed => {
                POLL_INTERVAL_THERE
            }
            Some(_) => return,
        };
        if self
            .last_check
            .is_some_and(|at| now.saturating_sub(at) < interval)
        {
            return;
        }
        if self.tree.root_error().is_some() {
            if !self.root_listing {
                self.list_root();
                self.last_check = Some(now);
            }
            return;
        }
        if self.checking {
            return;
        }
        let due = self.checks_due(now);
        self.last_check = Some(now);
        if !due.is_empty() {
            self.checking = self.lister.check(due);
        }
    }

    /// The folders the next check reads: listed (or failed), expanded
    /// folders seen within [`SEEN_WINDOW`] of `now`, at most [`POLL_LIMIT`],
    /// (on a server [`POLL_LIMIT_THERE`], seen at `now`), with the stamps of
    /// their listings. The root comes first; the rest go
    /// least recently checked first (never checked before all), then most
    /// recently seen, then by path. Each folder returned is recorded as
    /// checked at `now`, so with more folders than one check takes,
    /// successive checks rotate through all of them. Forgets folders not
    /// seen for longer.
    fn checks_due(&mut self, now: Duration) -> Vec<tree::Check> {
        let (window, limit) = match &self.there {
            None => (SEEN_WINDOW, POLL_LIMIT),
            Some(_) => (Duration::ZERO, POLL_LIMIT_THERE),
        };
        self.seen.retain(|_, at| now.saturating_sub(*at) <= window);
        let seen = &self.seen;
        self.checked.retain(|folder, _| seen.contains_key(folder));
        // A listed folder is checked by its stamp; one that failed (for
        // example while unreadable) is simply listed again.
        let mut due: Vec<Due> = self
            .seen
            .iter()
            .filter(|(folder, _)| self.tree.is_expanded(folder))
            .filter_map(|(folder, at)| {
                let stamp = match self.tree.stamp(folder) {
                    Some(stamp) => Some(stamp.clone()),
                    None if self.tree.failed(folder) => None,
                    None => return None,
                };
                let root = folder.as_os_str().is_empty();
                let checked = self.checked.get(folder).copied();
                Some(Due {
                    nested: !root,
                    checked,
                    seen: *at,
                    folder: folder.clone(),
                    stamp,
                })
            })
            .collect();
        due.sort_by(|a, b| {
            a.nested
                .cmp(&b.nested)
                .then_with(|| a.checked.cmp(&b.checked))
                .then_with(|| b.seen.cmp(&a.seen))
                .then_with(|| a.folder.cmp(&b.folder))
        });
        due.truncate(limit);
        due.into_iter()
            .map(|Due { folder, stamp, .. }| {
                self.checked.insert(folder.clone(), now);
                let links = self.tree.links(&folder, |name| {
                    self.visible_links.contains(&folder.join(name))
                });
                tree::Check {
                    folder,
                    stamp,
                    links,
                }
            })
            .collect()
    }

    /// List the root again (Retry, or polling while it is missing).
    fn list_root(&mut self) {
        if self.lister.request(PathBuf::new()).is_ok() {
            self.root_listing = true;
        }
    }

    /// Refresh: list the root and every expanded folder again. Shown rows
    /// stay until the new listings arrive.
    pub(crate) fn refresh(&mut self) {
        if self.tree.root_error().is_some() {
            if !self.root_listing {
                self.list_root();
            }
            return;
        }
        for folder in self.tree.refreshable() {
            self.request(folder);
        }
    }

    /// The red message shown instead of the tree while the root cannot be
    /// listed.
    pub(crate) fn root_message(&self) -> Option<String> {
        if self.unconnected_server().is_some() {
            return self.not_connected();
        }
        let error = self.tree.root_error()?;
        let root = crate::text::safe(&self.root.to_string_lossy());
        Some(if error == tree::NOT_FOUND {
            format!("Folder not found: {root}")
        } else {
            format!("{error}: {root}")
        })
    }

    /// Keep the selection on its entry after the rows change, or on the
    /// same index when the entry is gone.
    fn reselect(&mut self) {
        if let Some(index) = self.wanted.as_deref().and_then(|p| self.tree.index_of(p)) {
            self.selected = self.wanted.take();
            self.cursor = index;
            self.keep_visible();
            return;
        }
        let rows = self.tree.rows();
        if self.edit.is_some()
            && let Some(index) = self.tree.draft_index()
        {
            self.cursor = index;
        } else if let Some(index) = self.selected.as_deref().and_then(|p| self.tree.index_of(p)) {
            self.cursor = index;
        } else {
            self.cursor = self.cursor.min(rows.len().saturating_sub(1));
            // What is being renamed is found again when the new name is known.
            if !self.selected.as_deref().is_some_and(|p| self.is_moving(p)) {
                self.selected = rows
                    .get(self.cursor)
                    .and_then(|row| row.path().map(Path::to_path_buf));
            }
        }
        self.keep_visible();
    }

    /// Whether an Enter is that of a name whose field is gone. It is so once.
    fn takes_end_of_name(&mut self) -> bool {
        std::mem::take(&mut self.name_is_gone)
    }

    /// Select row `index` and scroll it into view.
    pub(crate) fn select(&mut self, index: usize) {
        self.name_is_gone = false;
        self.wanted = None;
        let rows = self.tree.rows();
        let index = index.min(rows.len().saturating_sub(1));
        self.cursor = index;
        self.selected = rows
            .get(index)
            .and_then(|row| row.path().map(Path::to_path_buf));
        self.keep_visible();
    }

    fn keep_visible(&mut self) {
        let shown = self.rows_shown.max(1);
        if self.cursor < self.top {
            self.top = self.cursor;
        } else if self.cursor >= self.top + shown {
            self.top = self.cursor + 1 - shown;
        }
        self.clamp_top();
    }

    fn clamp_top(&mut self) {
        let last = self
            .tree
            .rows()
            .len()
            .saturating_sub(self.rows_shown.max(1));
        self.top = self.top.min(last);
    }

    /// Record how many tree rows the layout shows. A name being typed
    /// stays in view when rows are taken away.
    pub(crate) fn set_rows_shown(&mut self, rows: usize) {
        if self.rows_shown != rows {
            self.rows_shown = rows;
            self.clamp_top();
            self.keep_edit_visible();
        }
    }

    /// Scroll the tree without moving the selection. A name being typed
    /// stays in view: the tree scrolls only as far as its row allows.
    pub(crate) fn scroll(&mut self, down: bool, rows: usize) {
        self.top = if down {
            self.top.saturating_add(rows)
        } else {
            self.top.saturating_sub(rows)
        };
        self.clamp_top();
        self.keep_edit_visible();
    }

    /// Keep the name field's row in view while one is open. A field
    /// scrolled out of the layout would lose the keyboard focus, which
    /// cancels it and discards the typed name.
    fn keep_edit_visible(&mut self) {
        if self.edit.is_some() && self.tree.draft_index() == Some(self.cursor) {
            self.keep_visible();
        }
    }

    /// Whether the name field's row is within the `rows` tree rows shown
    /// from the current scroll position.
    pub(crate) fn edit_in_view(&self, rows: usize) -> bool {
        self.edit.is_some()
            && self.root_message().is_none()
            && self
                .tree
                .draft_index()
                .is_some_and(|index| (self.top..self.top + rows).contains(&index))
    }

    /// List `folder` (root-relative) again after a change made here. A
    /// folder already shown keeps its rows until the new listing arrives.
    fn relist(&mut self, folder: &Path) {
        if self.tree.listed(folder) {
            self.request(folder.to_path_buf());
        } else {
            self.request_wanted();
        }
    }

    /// List `folder` (root-relative) again after an entry in it was created
    /// or renamed here, and ignore the answer to anything asked for before
    /// now. Such a listing (from a check or Refresh already on its way) may
    /// have been read before the change: applied afterwards, it would show
    /// the old name, drop the renamed folder's expanded state with
    /// everything inside it, and save that.
    ///
    /// Nothing is ignored unless a new listing is on its way to replace it.
    fn relist_changed(&mut self, folder: &Path) {
        self.changed_after = self.lister.sent();
        if self.tree.listed(folder) {
            self.stale.insert(folder.to_path_buf(), self.changed_after);
        }
        self.relist(folder);
    }

    /// Select the row for `path` as soon as it is shown.
    fn select_path(&mut self, path: &Path) {
        self.wanted = Some(path.to_path_buf());
        self.reselect();
    }

    /// Show the name field's rows (and its error) in the tree, and select
    /// the field's row. Once the field is closed its rows are gone and the
    /// rows below them have moved, so the selection returns to its entry.
    fn sync_draft(&mut self) {
        let draft = self
            .edit
            .as_ref()
            .map(|edit| (edit.draft.clone(), edit.error.clone()));
        self.tree.set_draft(draft);
        if let Some(index) = self.tree.draft_index() {
            self.cursor = index;
            if let Draft::Rename(path) = &self.edit.as_ref().expect("an open edit").draft {
                self.selected = Some(path.clone());
            }
            self.keep_visible();
        } else {
            self.reselect();
        }
    }

    /// The menu's target, or the selected entry, as an entry and its kind.
    fn target_or_selected(
        &self,
        target: Option<Option<(PathBuf, Kind)>>,
    ) -> Option<(PathBuf, Kind)> {
        match target {
            Some(target) => target,
            None => self.selected_entry().map(|(path, kind, _)| (path, kind)),
        }
    }

    /// The selected row's entry, if it is an entry row.
    fn selected_entry(&self) -> Option<(PathBuf, Kind, bool)> {
        match &self.tree.rows().get(self.cursor)?.kind {
            RowKind::Entry {
                path,
                kind,
                expanded,
                ..
            } => Some((path.clone(), *kind, *expanded)),
            _ => None,
        }
    }

    /// The selected row's mark, if it is an entry row.
    fn selected_mark(&self) -> Option<&Mark> {
        match &self.tree.rows().get(self.cursor)?.kind {
            RowKind::Entry { mark, .. } => Some(mark),
            _ => None,
        }
    }

    /// Expand or collapse a folder and request what it needs listed. A
    /// folder expanded again is listed again; its rows stay meanwhile.
    fn set_expanded(&mut self, folder: &Path, expand: bool) {
        if self.tree.set_expanded(folder, expand) {
            self.touch();
            if expand && self.tree.listed(folder) {
                self.relist(folder);
            }
            self.request_wanted();
            if expand
                && self.not_connected().is_some()
                && let Some(hold) = self.there.as_ref().and_then(|there| there.hold.as_ref())
            {
                // The user waits for it now.
                hold.restart(Cause::Session);
            }
        }
    }

    /// Show or hide hidden names.
    pub(crate) fn set_show_hidden(&mut self, show: bool) {
        if self.tree.show_hidden() != show {
            self.tree.set_show_hidden(show);
            self.touch();
            self.request_wanted();
        }
    }

    pub(crate) fn set_show_buttons(&mut self, show: bool) {
        if self.show_buttons != show {
            self.show_buttons = show;
            self.touch();
        }
    }

    pub(crate) fn set_collapsed(&mut self, collapsed: bool) {
        if self.collapsed != collapsed {
            self.collapsed = collapsed;
            self.dragging = false;
            self.touch();
        }
    }

    /// Set the chosen width, clamped as the layout would for `columns`. A
    /// request that leaves the panel as wide as it is shown changes
    /// nothing: a wider width chosen in a wider terminal, shown capped
    /// here, stays the saved one.
    pub(crate) fn set_width(&mut self, width: u16, columns: u16) {
        let Geometry::Open(effective) = geometry(columns, width.max(MIN_WIDTH), false) else {
            return;
        };
        if self.effective_width(columns) != Some(effective) {
            self.width = effective;
            self.touch();
        }
    }

    /// The width the layout currently gives the panel, if it is open.
    pub(crate) fn effective_width(&self, columns: u16) -> Option<u16> {
        match geometry(columns, self.width, self.collapsed) {
            Geometry::Open(width) => Some(width),
            _ => None,
        }
    }

    /// The state to save once it has been unchanged for [`SAVE_DELAY`].
    fn due(&mut self, now: Duration) -> Option<FolderPanel> {
        if self.changed {
            self.changed = false;
            self.changed_at = Some(now);
        }
        let at = self.changed_at?;
        (now.saturating_sub(at) >= SAVE_DELAY).then(|| self.take())
    }

    /// The unsaved state, saved now regardless of the delay.
    fn flush(&mut self) -> Option<FolderPanel> {
        self.unsaved.then(|| self.take())
    }

    fn take(&mut self) -> FolderPanel {
        self.changed = false;
        self.changed_at = None;
        self.unsaved = false;
        self.state()
    }

    /// Whether `path` (absolute) is the file of row `index`.
    pub(crate) fn shows(&self, index: usize, path: &Path) -> bool {
        self.tree.rows()[index]
            .path()
            .is_some_and(|relative| self.root.join(relative) == path)
    }
}

impl AppState {
    /// Follow the window's session: build a panel when a folder session is
    /// attached, and save the previous panel's unsaved state when it is
    /// left. Also apply finished listings and save debounced changes.
    pub(crate) fn folder_tick(&mut self, now: Duration) -> Option<Intent> {
        let session = self.screen.session.as_ref();
        let current = self.folder.as_ref().map(|panel| panel.session);
        let mut saves = Vec::new();
        // An ordinary session has no panel: compare with the session the
        // panel was last built for, not the panel's, or every tick redraws.
        // A rename elsewhere can also move this session's folder.
        let moved = self.folder.as_ref().is_some_and(|panel| {
            session.and_then(|row| row.folder.as_deref()) != Some(panel.root.as_path())
        });
        let connections = self.connections.as_ref();
        if session.map(|row| row.id) != self.folder_attached
            || current.is_some_and(|current| Some(current) != self.folder_attached)
            || moved
        {
            self.folder_attached = session.map(|row| row.id);
            if let Some(mut old) = self.folder.take() {
                // The editor may still answer the old panel's requests.
                self.folder_requests = self.folder_requests.max(old.requests);
                if let Some(state) = old.flush() {
                    // Offered below; kept until the editor accepts it.
                    let parting = &mut self.folder_saves;
                    parting.waiting.retain(|(id, _)| *id != old.session);
                    parting.waiting.push((old.session, state));
                    parting.due = now;
                }
            }
            self.folder = session.and_then(|row| Panel::new(row, connections));
            if let Some(panel) = &mut self.folder {
                panel.requests = self.folder_requests;
            }
            // Folder Options, the context menu and the Delete confirmation
            // act on the panel that was just replaced: its rows and root.
            if matches!(
                self.modal,
                Some(Modal::FolderOptions | Modal::FolderMenu(_) | Modal::FolderDelete(_))
            ) {
                self.modal = None;
                self.opener = None;
                self.capture = None;
                self.focus = Some(Control::Content);
            }
            self.dirty = true;
            self.refresh_status();
        }
        // Focus leaving the name field (to the document, a dialog, another
        // control) ends it.
        if !self.folder_naming() {
            self.folder_leave_name();
        }
        self.folder_delete_tick();
        if self.modal.is_some() || self.help {
            self.folder_end_drag();
        }
        let focused = self.folder_focused();
        let mut revoke_paste = false;
        let has_joined = !self.waits();
        let connections = self.connections.as_ref();
        if let Some(panel) = &mut self.folder {
            if has_joined {
                panel.join(connections);
            }
            self.dirty |= panel.follow();
            panel.schedule(now);
            let wait = panel.wait(now);
            if panel.poll() {
                self.dirty = true;
            }
            let notice = panel.notice.take();
            revoke_paste = notice.is_some();
            // A link that cannot be followed explains itself in the status
            // line once when the user selects it.
            let selected = focused.then(|| panel.selected.clone()).flatten();
            let problem = if panel.announced != selected {
                panel.announced.clone_from(&selected);
                match panel.selected_mark() {
                    Some(Mark::Problem(problem)) if selected.is_some() => Some(problem.clone()),
                    _ => None,
                }
            } else {
                None
            };
            if self.focus == Some(Control::FolderName) && notice.is_some() {
                self.focus = Some(Control::FolderTree);
            }
            if let Some(message) = notice.or(problem).or(wait) {
                self.message(&message);
            }
        }
        if revoke_paste {
            // The panel closed its name field itself (its place vanished):
            // a paste still on its way to the field has nowhere to go.
            self.folder_revoke_field_paste();
        }
        let parting = &mut self.folder_saves;
        parting.offered.clear();
        parting.offered_at = now;
        parting.offered_attached = false;
        if now >= parting.due {
            for (id, state) in parting.waiting.drain(..) {
                saves.push(Intent::Editor(Action::SaveFolderPanel(id, state.clone())));
                parting.offered.push((id, state));
            }
        }
        if let Some(panel) = &mut self.folder
            && let Some(state) = panel.due(now)
        {
            // This newer state replaces one still waiting for the session.
            parting.waiting.retain(|(id, _)| *id != panel.session);
            parting.offered_attached = true;
            saves.push(Intent::Editor(Action::SaveFolderPanel(
                panel.session,
                state,
            )));
        }
        match saves.len() {
            0 => None,
            1 => saves.pop(),
            _ => Some(Intent::Sequence(saves)),
        }
    }

    /// The panel's unsaved state, for Quit.
    pub(crate) fn folder_flush(&mut self) -> Option<Action> {
        let panel = self.folder.as_mut()?;
        let state = panel.flush()?;
        Some(Action::SaveFolderPanel(panel.session, state))
    }

    /// The editor refused the saves the last [`Self::folder_tick`] offered:
    /// keep each for the session it belongs to. A parting save waits for
    /// the save delay; the attached panel's state is marked unsaved again.
    /// (A sequence stops at its first refusal, so a save before it may
    /// have been accepted; saving that state once more is harmless.)
    pub(crate) fn folder_tick_refused(&mut self) {
        let parting = &mut self.folder_saves;
        if !parting.offered.is_empty() {
            let offered = std::mem::take(&mut parting.offered);
            parting.waiting.splice(0..0, offered);
            parting.due = parting.offered_at + SAVE_DELAY;
        }
        if std::mem::take(&mut parting.offered_attached) {
            self.folder_retry();
        }
    }

    /// A save was refused; keep the state unsaved so it is tried again.
    pub(crate) fn folder_retry(&mut self) {
        if let Some(panel) = &mut self.folder {
            panel.touch();
        }
    }

    /// End a divider drag whose release may never arrive: the terminal lost
    /// focus, or Help or a dialog opened over the panel.
    pub(crate) fn folder_end_drag(&mut self) {
        if let Some(panel) = &mut self.folder {
            panel.dragging = false;
        }
    }

    /// A dispatched save of session `id`'s panel failed: keep its state
    /// unsaved so Quit (or leaving the session) saves it again. It is not
    /// retried on a timer, which would repeat the error while storage fails.
    pub(crate) fn folder_unsaved(&mut self, id: crate::recovery::Id) {
        if let Some(panel) = &mut self.folder
            && panel.session == id
        {
            panel.unsaved = true;
        }
    }

    /// Whether `control` belongs to the side panel.
    pub(crate) fn folder_control(control: Control) -> bool {
        matches!(
            control,
            Control::FolderOptions
                | Control::FolderCollapse
                | Control::FolderExpand
                | Control::FolderAction(_)
                | Control::FolderRetry
                | Control::FolderTree
                | Control::FolderRow(_)
                | Control::FolderDivider
                | Control::FolderName
        )
    }

    /// Whether keyboard focus is in the panel.
    pub(crate) fn folder_focused(&self) -> bool {
        self.modal.is_none()
            && !self.help
            && self
                .focus
                .is_some_and(|focus| Self::folder_control(focus) && focus != Control::FolderExpand)
    }

    /// Whether the inline name field has keyboard focus.
    pub(crate) fn folder_naming(&self) -> bool {
        self.modal.is_none()
            && !self.help
            && self.focus == Some(Control::FolderName)
            && self
                .folder
                .as_ref()
                .is_some_and(|panel| panel.edit.is_some())
    }

    /// Say that nothing in the folder can be changed while its server is not
    /// connected. Returns whether that is so.
    fn folder_not_connected(&mut self) -> bool {
        let Some(message) = self.folder.as_ref().and_then(Panel::not_connected) else {
            return false;
        };
        self.show_notice(StatusMessage::new(Severity::Warning, &message));
        true
    }

    /// Report why the tree cannot be changed while the root is missing.
    /// Returns whether it is missing.
    fn folder_root_missing(&mut self) -> bool {
        let Some(message) = self.folder.as_ref().and_then(Panel::root_message) else {
            return false;
        };
        self.show_notice(StatusMessage::new(Severity::Warning, &message));
        true
    }

    /// Start New File or New Folder for `target` (the menu's), or for the
    /// selected row: inside a folder, next to a file, or in the root.
    fn folder_begin_new(&mut self, target: Option<Option<(PathBuf, Kind)>>, directory: bool) {
        if self.folder_not_connected() || self.folder_root_missing() {
            return;
        }
        let Some(panel) = self.folder.as_mut() else {
            self.message(NOT_FOLDER);
            return;
        };
        if panel.sent.is_some() {
            self.folder_waits();
            return;
        }
        if panel.deleting.is_some() {
            self.message(WAIT_FOR_DELETE);
            return;
        }
        let folder = match panel.target_or_selected(target) {
            Some((path, Kind::Folder)) => {
                // A link that leads back above itself never expands, so no
                // row could hold the field: refuse as Enter does. A folder
                // that is no longer shown is not expanded either; the
                // check below reports it.
                let looped = panel.tree.index_of(&path).map(|index| {
                    matches!(
                        panel.tree.rows()[index].kind,
                        RowKind::Entry {
                            mark: Mark::Loop,
                            ..
                        }
                    )
                });
                match looped {
                    Some(true) => {
                        let name = tree::display_name(path.file_name().unwrap_or_default());
                        self.message(&format!("{name} leads back to a folder above it."));
                        return;
                    }
                    Some(false) => panel.set_expanded(&path, true),
                    None => {}
                }
                path
            }
            Some((path, _)) => path.parent().map(Path::to_path_buf).unwrap_or_default(),
            None => PathBuf::new(),
        };
        panel.set_collapsed(false);
        // A placeholder name: the check is on where the folder really is.
        let outside = panel
            .outside(&folder.join("new"))
            .and_then(|real| Some(outside_warning("Creating", &panel.root, real.parent()?)));
        let kind = if directory { Kind::Folder } else { Kind::File };
        let location = panel.location(&folder);
        panel.edit = Some(Edit {
            draft: Draft::New { folder, kind },
            field: NameField::new("", 0..0),
            error: None,
            request: None,
            warning: outside,
            location,
        });
        panel.sync_draft();
        if !self.folder_edit_shown() {
            return;
        }
        self.focus = Some(Control::FolderName);
        self.dirty = true;
        self.folder_revoke_field_paste();
        self.refresh_status();
    }

    /// Whether the name field that was just opened has a row to show it.
    ///
    /// The context menu's entry, or the folder New would create in, may
    /// have gone from the tree while the menu was open. A field without a
    /// row could not be seen, would take the keyboard focus and then lose
    /// it to the document: it is closed again and the status line says
    /// what is gone.
    fn folder_edit_shown(&mut self) -> bool {
        let Some(panel) = self.folder.as_mut() else {
            return false;
        };
        if panel.tree.draft_index().is_some() {
            return true;
        }
        let gone = panel.edit.take().map(|edit| match edit.draft {
            Draft::New { folder, .. } => folder,
            Draft::Rename(path) => path,
        });
        panel.sync_draft();
        let name = gone
            .as_deref()
            .and_then(Path::file_name)
            .map(tree::display_name)
            .unwrap_or_default();
        self.message(&format!("{name} no longer exists."));
        self.dirty = true;
        false
    }

    /// Start Rename for `target` (the menu's), or for the selected row. The
    /// root cannot be renamed, under any spelling.
    fn folder_begin_rename(&mut self, target: Option<Option<(PathBuf, Kind)>>) {
        if self.folder_not_connected() || self.folder_root_missing() {
            return;
        }
        let Some(panel) = self.folder.as_mut() else {
            self.message(NOT_FOLDER);
            return;
        };
        if panel.sent.is_some() {
            self.folder_waits();
            return;
        }
        if panel.deleting.is_some() {
            self.message(WAIT_FOR_DELETE);
            return;
        }
        let Some((path, kind)) = panel.target_or_selected(target) else {
            return;
        };
        if panel.holds_root(&path) {
            self.message("The folder root cannot be renamed.");
            return;
        }
        panel.set_collapsed(false);
        let shown = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let selected = name::stem(&shown, kind == Kind::Folder);
        let outside = panel
            .outside(&path)
            .map(|real| outside_warning("Renaming", &panel.root, &real));
        let location = path.parent().and_then(|folder| panel.location(folder));
        panel.edit = Some(Edit {
            draft: Draft::Rename(path),
            field: NameField::new(&shown, selected),
            error: None,
            request: None,
            warning: outside,
            location,
        });
        panel.sync_draft();
        if !self.folder_edit_shown() {
            return;
        }
        self.focus = Some(Control::FolderName);
        self.dirty = true;
        self.folder_revoke_field_paste();
        self.refresh_status();
    }

    /// Start Delete for `target` (the menu's), or for the selected row: open
    /// the confirmation and start surveying the entry. The root cannot be
    /// deleted, under any spelling.
    fn folder_begin_delete(&mut self, target: Option<Option<(PathBuf, Kind)>>) {
        if self.folder_not_connected() || self.folder_root_missing() {
            return;
        }
        let Some(panel) = self.folder.as_mut() else {
            self.message(NOT_FOLDER);
            return;
        };
        if panel.sent.is_some() {
            self.folder_waits();
            return;
        }
        if panel.deleting.is_some() {
            self.message(WAIT_FOR_DELETE);
            return;
        }
        let Some((relative, kind)) = panel.target_or_selected(target) else {
            return;
        };
        if relative.as_os_str().is_empty() {
            return;
        }
        let path = panel.root.join(&relative);
        if panel.holds_root(&relative) {
            self.message(ROOT_NOT_DELETED);
            return;
        }
        let id = panel.requests + 1;
        let (counter, server) = match &panel.there {
            None => (delete::Counter::start(id, path.clone()), None),
            Some(there) => {
                // It was there a moment ago.
                let Some(State::LoggedIn(files, _)) = there.hold.as_ref().map(Hold::state) else {
                    let text = refused_without_connection(&there.server.name);
                    self.show_notice(StatusMessage::new(Severity::Warning, &text));
                    return;
                };
                let (root, work) = (panel.root.clone(), self.working_folder.clone());
                let counter = delete::Counter::start_there(id, path.clone(), root, files, work);
                (counter, Some(there.server.clone()))
            }
        };
        panel.requests = id;
        panel.counter = Some(counter);
        let name = tree::display_name(relative.file_name().unwrap_or_default());
        let outside = panel.outside(&relative).map(|real| delete::Outside {
            root: folder::base_name(&panel.root),
            real,
        });
        self.modal = Some(Modal::FolderDelete(Box::new(delete::Dialog {
            id,
            server,
            outside,
            path,
            relative,
            name,
            listed_folder: kind == Kind::Folder,
            stage: delete::Stage::Confirm,
            survey: delete::Survey::default(),
            slow: false,
            cancel: Cancellation::default(),
        })));
        self.opener = Some(Control::FolderTree);
        self.focus = Some(Control::FolderDeleteCancel);
        self.capture = None;
        self.dirty = true;
        self.folder_delete_tick();
    }

    /// Feed the open Delete confirmation from its counter, and stop a
    /// counter whose dialog is gone.
    fn folder_delete_tick(&mut self) {
        let Some(panel) = self.folder.as_mut() else {
            return;
        };
        let Some(counter) = &panel.counter else {
            return;
        };
        let Some(Modal::FolderDelete(dialog)) = &mut self.modal else {
            panel.counter = None;
            return;
        };
        if dialog.id != counter.id {
            panel.counter = None;
            return;
        }
        let survey = counter.snapshot();
        let slow = counter.slow();
        if dialog.survey != survey || dialog.slow != slow {
            // The server knows better than what was listed.
            if let Some(counted) = &survey.there {
                dialog.outside = counted.is_outside.then(|| delete::Outside {
                    root: folder::base_name(&panel.root),
                    real: counted.noted.real().to_owned(),
                });
            }
            dialog.survey = survey;
            dialog.slow = slow;
            self.dirty = true;
        }
        if dialog.survey.done {
            panel.counter = None;
        }
    }

    /// Keys while the Delete confirmation is open. `None` leaves Escape to
    /// the ordinary dismissal; nothing else reaches the panel behind it.
    fn folder_delete_command(
        &mut self,
        command: Command,
        layout: &LayoutSnapshot,
    ) -> Option<Option<Intent>> {
        let Some(Modal::FolderDelete(dialog)) = &mut self.modal else {
            return None;
        };
        let checking = dialog.stage == delete::Stage::Checking;
        match command {
            // A confirmed delete is being checked.
            Command::Cancel if checking => {
                self.folder_delete_give_up();
                Some(None)
            }
            Command::Cancel => None,
            Command::Tab | Command::FocusNext | Command::FocusPrevious | Command::Move(..) => {
                self.focus = layout.next(
                    self.focus,
                    matches!(
                        command,
                        Command::FocusPrevious | Command::Move(Movement::Left | Movement::Up, _)
                    ),
                );
                self.dirty = true;
                Some(None)
            }
            Command::Activate | Command::Newline => {
                let confirm = matches!(
                    self.focus,
                    Some(Control::FolderDeleteConfirm | Control::FolderDeleteAnyway)
                ) && self.focus.is_some_and(|focus| layout.contains(focus));
                if checking {
                    if self.focus == Some(Control::FolderDeleteCancel) {
                        self.folder_delete_give_up();
                    }
                    return Some(None);
                }
                if !confirm {
                    self.folder_delete_close();
                    return Some(None);
                }
                let entry = dialog.ready()?;
                // Without its panel nothing can be sent, and a dialog left
                // waiting for an answer could never be dismissed.
                let Some(root) = self.folder.as_ref().map(|panel| panel.root.clone()) else {
                    self.folder_delete_close();
                    return Some(None);
                };
                let confirmed = match &dialog.stage {
                    delete::Stage::Unsaved(files) => {
                        Some(files.iter().map(|file| file.path.clone()).collect())
                    }
                    _ => None,
                };
                dialog.stage = delete::Stage::Checking;
                let request = DeleteRequest {
                    id: dialog.id,
                    path: dialog.path.clone(),
                    root,
                    entry,
                    confirmed,
                    cancel: dialog.cancel.clone(),
                };
                self.focus = dialog.can_cancel().then_some(Control::FolderDeleteCancel);
                self.capture = None;
                self.dirty = true;
                Some(Some(Intent::Editor(Action::FolderDelete(request))))
            }
            _ => Some(None),
        }
    }

    /// The user does not want what they have confirmed, as long as the editor
    /// asks the server about it. Returns whether there is such a dialog, which is
    /// closed. What the server was asked for by then is still done, and the
    /// editor's answer says so.
    pub(super) fn folder_delete_give_up(&mut self) -> bool {
        let Some(Modal::FolderDelete(dialog)) = &self.modal else {
            return false;
        };
        let is_asked = dialog.stage == delete::Stage::Checking && dialog.can_cancel();
        if is_asked {
            dialog.cancel.cancel();
            self.folder_delete_close();
        }
        is_asked
    }

    /// Close the Delete confirmation and return focus to the tree.
    fn folder_delete_close(&mut self) {
        if matches!(self.modal, Some(Modal::FolderDelete(_))) {
            self.modal = None;
            self.opener = None;
            self.focus = Some(Control::FolderTree);
            self.capture = None;
            self.dirty = true;
        }
    }

    /// The editor's answers about a confirmed delete.
    pub(super) fn folder_delete_reply(&mut self, id: u64, reply: DeleteReply) {
        let current = matches!(&self.modal, Some(Modal::FolderDelete(dialog))
            if dialog.id == id && dialog.stage == delete::Stage::Checking);
        match reply {
            DeleteReply::Unsaved(files) if current => {
                if let Some(Modal::FolderDelete(dialog)) = &mut self.modal {
                    dialog.stage = delete::Stage::Unsaved(files);
                }
                self.focus = Some(Control::FolderDeleteCancel);
                self.dirty = true;
            }
            DeleteReply::Refused(reason) if current => {
                self.folder_delete_close();
                self.show_notice(StatusMessage::new(Severity::Warning, &reason));
            }
            DeleteReply::Started if current => {
                let Some(Modal::FolderDelete(dialog)) = &self.modal else {
                    return;
                };
                let (relative, name) = (dialog.relative.clone(), dialog.name.clone());
                self.folder_delete_close();
                self.message(&format!("Deleting {name}…"));
                if let Some(panel) = &mut self.folder {
                    panel.deleting = Some((id, relative, name));
                }
            }
            DeleteReply::Progress(deleted) => {
                if let Some((running, _, name)) =
                    self.folder.as_ref().and_then(|p| p.deleting.as_ref())
                    && *running == id
                {
                    let start = format!("Deleting {name}…");
                    let text = format!(
                        "{start} {deleted} {} deleted",
                        if deleted == 1 { "item" } else { "items" }
                    );
                    self.continue_notice(&start, &text);
                }
            }
            DeleteReply::Done(result) => {
                let Some(panel) = self.folder.as_mut() else {
                    return;
                };
                let Some((_, relative, name)) =
                    panel.deleting.take_if(|(running, ..)| *running == id)
                else {
                    return;
                };
                self.dirty = true;
                match result {
                    Ok(_) => {
                        let next = panel.tree.after_removal(&relative);
                        let selected = panel
                            .selected
                            .as_deref()
                            .is_none_or(|selected| selected.starts_with(&relative));
                        panel.tree.removed(&relative);
                        panel.touch();
                        if selected {
                            match next {
                                Some(next) => panel.select_path(&next),
                                None => panel.select(0),
                            }
                        } else {
                            panel.reselect();
                        }
                        let server = panel.there.as_ref().map(|there| &there.server);
                        let text = deleted_message(&name, server);
                        self.message(&text);
                    }
                    Err(reason) => {
                        // Some of it may be gone: list what remains.
                        let parent = relative.parent().map(Path::to_path_buf).unwrap_or_default();
                        let listed: Vec<PathBuf> = panel
                            .tree
                            .expanded()
                            .into_iter()
                            .filter(|folder| folder.starts_with(&relative))
                            .collect();
                        panel.relist(&parent);
                        for folder in listed {
                            panel.relist(&folder);
                        }
                        let is_on_server = panel.is_on_server();
                        let notice = StatusMessage::new(Severity::Warning, &reason);
                        if is_on_server {
                            self.show_outcome(notice);
                        } else {
                            self.show_notice(notice);
                        }
                    }
                }
            }
            // A late answer for a dialog that is gone or no longer waiting.
            _ => {}
        }
    }

    /// A name field opened, closed or was sent: a paste begun for the field
    /// before, or whose text is still on its way to it, must not reach the
    /// next field. A paste into a Find field is not the panel's to drop.
    fn folder_revoke_field_paste(&mut self) {
        self.field_generation = self.field_generation.wrapping_add(1);
        if self
            .field_paste
            .as_ref()
            .is_some_and(|pending| pending.search_field.is_none())
        {
            self.field_paste = None;
            self.field_submit = None;
        }
    }

    /// The warning of a name edit that acts outside the opened folder. It has
    /// the status row until the edit ends.
    pub(super) fn folder_warning(&self) -> Option<&StatusMessage> {
        self.folder.as_ref()?.edit.as_ref()?.warning.as_ref()
    }

    /// Close the name field without changing anything.
    pub(crate) fn folder_cancel_edit(&mut self) {
        let Some(panel) = self.folder.as_mut() else {
            return;
        };
        if panel.edit.take().is_some() {
            panel.sync_draft();
            if self.focus == Some(Control::FolderName) {
                self.focus = Some(Control::FolderTree);
            }
            self.dirty = true;
            self.folder_revoke_field_paste();
            self.refresh_status();
        }
    }

    /// The user leaves the name field. A name that was not sent is dropped. A
    /// server can take long to answer, so the field closes and the status row
    /// tells later what became of it. The answer of this computer comes at once,
    /// and the field waits for it.
    fn folder_leave_name(&mut self) {
        let ends = self.folder.as_ref().is_some_and(|panel| {
            let edit = panel.edit.as_ref();
            edit.is_some_and(|edit| edit.request.is_none() || panel.is_on_server())
        });
        if ends {
            self.folder_cancel_edit();
        }
    }

    /// Enter: validate the name and send the request, or show why not.
    pub(super) fn folder_commit(&mut self) -> Option<Intent> {
        self.folder_waits();
        let panel = self.folder.as_mut()?;
        let root = panel.root.clone();
        let server = panel.there.as_ref().map(|there| there.server.clone());
        let not_connected = panel.not_connected();
        let edit = panel.edit.as_mut()?;
        if edit.request.is_some() {
            return None;
        }
        // The shown name left exactly as it was renames nothing. This is
        // checked on the text before trimming and validation: an entry named
        // with surrounding spaces or with characters a typed name may not
        // use keeps its name, as does a name shown lossily because it is
        // not UTF-8.
        if let Draft::Rename(path) = &edit.draft
            && path
                .file_name()
                .is_some_and(|old| old.to_string_lossy() == edit.field.text.as_str())
        {
            self.folder_cancel_edit();
            return None;
        }
        let name = match name::validate(&edit.field.text) {
            Ok(name) => name,
            Err(error) => {
                edit.error = Some(error.into());
                panel.sync_draft();
                self.dirty = true;
                return None;
            }
        };
        if not_connected.is_some() {
            edit.error = not_connected;
            panel.sync_draft();
            self.dirty = true;
            return None;
        }
        // A link in the folder's path changed while the name was edited:
        // show where the action would now happen, and act only on the next
        // Enter.
        let (folder, entry, verb) = match &edit.draft {
            Draft::New { folder, .. } => (folder.clone(), folder.join("new"), "Creating"),
            Draft::Rename(path) => {
                let folder = path.parent().map(Path::to_path_buf);
                (folder.unwrap_or_default(), path.clone(), "Renaming")
            }
        };
        let now = panel.location(&folder);
        let changed = panel.edit.as_ref()?.location != now;
        let real = changed.then(|| panel.outside(&entry)).flatten();
        let edit = panel.edit.as_mut()?;
        if changed {
            let shown = match (&edit.draft, &real) {
                (Draft::New { .. }, Some(real)) => real.parent().map(Path::to_path_buf),
                (_, real) => real.clone(),
            };
            edit.warning = shown
                .as_deref()
                .map(|real| outside_warning(verb, &root, real));
            edit.location = now;
            edit.error = Some(match &shown {
                Some(real) => format!(
                    "The folder changed: this now acts outside {} at {}. Press Enter to continue.",
                    folder::base_name(&root),
                    real.display()
                ),
                None => {
                    "The folder changed while the name was edited. Press Enter to continue.".into()
                }
            });
            panel.sync_draft();
            self.dirty = true;
            self.refresh_status();
            return None;
        }
        let location = edit.location.clone();
        let (kind, sent) = match &edit.draft {
            Draft::New { folder, kind } => (
                EntryKind::Create {
                    folder: root.join(folder),
                    name,
                    directory: *kind == Kind::Folder,
                },
                Sent::New {
                    directory: *kind == Kind::Folder,
                },
            ),
            Draft::Rename(path) => {
                // A name that is not UTF-8 was shown lossily: keep its bytes
                // wherever the text was left as it was.
                let name = match path.file_name() {
                    Some(old) if old.to_str().is_none() => name::splice_lossy(old, &name),
                    _ => name,
                };
                // An edit that trims back to the same name renames nothing.
                if path.file_name() == Some(name.as_os_str()) {
                    self.folder_cancel_edit();
                    return None;
                }
                (
                    EntryKind::Rename {
                        from: root.join(path),
                        name,
                    },
                    Sent::Rename { from: path.clone() },
                )
            }
        };
        if let Sent::Rename { from } = &sent {
            panel.tree.set_renaming(Some(from.clone()));
        }
        panel.requests += 1;
        let id = panel.requests;
        edit.request = Some(id);
        edit.error = None;
        panel.sent = Some((id, sent));
        (panel.sent_at, panel.is_wait_told) = (None, false);
        panel.sync_draft();
        self.dirty = true;
        self.folder_revoke_field_paste();
        Some(Intent::Editor(Action::FolderEntry(EntryRequest {
            id,
            kind,
            server,
            location,
        })))
    }

    /// A click elsewhere in the panel: keep a valid name, drop an invalid one.
    fn folder_commit_or_cancel(&mut self) -> Option<Intent> {
        let valid =
            self.folder.as_ref()?.edit.as_ref().is_some_and(|edit| {
                edit.request.is_none() && name::validate(&edit.field.text).is_ok()
            });
        if valid {
            self.folder_commit()
        } else {
            self.folder_leave_name();
            None
        }
    }

    /// End the name field for a press on `hit`, as
    /// [`Self::folder_commit_or_cancel`] does, and say what is under the
    /// pointer afterwards.
    ///
    /// `hit` comes from the layout drawn before the press. Cancelling the
    /// field removes its row (New) and its error row, so every row below
    /// moves up: a row is found again by its entry, and a row without one
    /// (or whose entry is no longer shown) becomes the tree's empty space.
    fn folder_end_edit_at(&mut self, hit: Option<Control>) -> (Option<Intent>, Option<Control>) {
        let Some(Control::FolderRow(index)) = hit else {
            return (self.folder_commit_or_cancel(), hit);
        };
        let before = self.folder.as_ref().map(|panel| {
            let entry = panel.tree.rows().get(index).and_then(|row| row.path());
            (panel.tree.revision(), entry.map(Path::to_path_buf))
        });
        let intent = self.folder_commit_or_cancel();
        let hit = match (&self.folder, before) {
            (Some(panel), Some((revision, entry))) if panel.tree.revision() != revision => entry
                .and_then(|entry| panel.tree.index_of(&entry))
                .map_or(Control::FolderTree, Control::FolderRow),
            _ => Control::FolderRow(index),
        };
        (intent, Some(hit))
    }

    /// The connection ended before the server said whether it has done what the
    /// panel asked for. The name field goes, as it could no longer be right,
    /// and the panel waits for the answer, which comes after the reconnect.
    pub(super) fn folder_entry_lost(&mut self, id: u64, message: &str) {
        self.show_outcome(StatusMessage::new(Severity::Info, message));
        self.dirty = true;
        let Some(panel) = self.folder.as_mut().filter(|panel| panel.awaits(id)) else {
            return;
        };
        panel.menu_after_entry = false;
        // This message says it too.
        panel.is_wait_told = true;
        let edit = panel.edit.take_if(|edit| edit.request == Some(id));
        panel.sync_draft();
        if edit.is_some() && self.focus == Some(Control::FolderName) {
            self.focus = Some(Control::FolderTree);
        }
    }

    /// The answer to a create or rename request for a server. The panel that
    /// asked can be gone by now: the user has been in another session, and the
    /// one on screen has a new panel. The status row tells it then.
    pub(super) fn folder_server_answer(&mut self, answer: ServerAnswer) -> Option<Intent> {
        // On the way to another session the panel is still there, but not for
        // long enough to show anything.
        let session = self.screen.session.as_ref().map(|session| session.id);
        let is_awaited = self.switching.is_none()
            && self
                .folder
                .as_ref()
                .is_some_and(|panel| Some(panel.session) == session && panel.awaits(answer.id));
        let intent = self.folder_entry_done(answer.id, answer.result);
        if !is_awaited || answer.was_lost {
            self.show_outcome(StatusMessage::new(Severity::Info, &answer.told));
        }
        intent
    }

    /// The editor's answer to a create or rename request.
    ///
    /// The answer of a server can take a while. When the user has gone on to
    /// something else by then, that keeps the keyboard, and the document on
    /// screen stays.
    pub(super) fn folder_entry_done(
        &mut self,
        id: u64,
        result: Result<PathBuf, String>,
    ) -> Option<Intent> {
        let naming = self.folder_naming();
        let panel = self.folder.as_mut()?;
        let sent = match panel.sent.take() {
            Some((sent_id, sent)) if sent_id == id => sent,
            other => {
                panel.sent = other;
                return None;
            }
        };
        panel.tree.set_renaming(None);
        // Only a new listing tells where the folder is now.
        if panel.is_on_server() && matches!(&result, Err(error) if error == MOVED) {
            for folder in panel.tree.asked() {
                panel.request(folder);
            }
        }
        // A deferred Shift+F10 survives only a successful answer that arrives
        // while nothing else has taken over; every other path drops it.
        let deferred_menu = std::mem::take(&mut panel.menu_after_entry);
        let open = panel
            .edit
            .as_ref()
            .is_some_and(|edit| edit.request == Some(id));
        let server = panel.there.as_ref().map(|there| there.server.name.clone());
        let attends = open && (server.is_none() || naming);
        if let Some(server) = &server {
            self.withdraw_notice(&waiting_for(server));
        }
        self.dirty = true;
        let path = match result {
            Ok(path) => path,
            Err(error) => {
                let naming = self.focus == Some(Control::FolderName) && self.modal.is_none();
                let panel = self.folder.as_mut()?;
                let selected = panel.selected.as_deref();
                if selected.is_some_and(|selected| panel.tree.index_of(selected).is_none()) {
                    // It was kept as long as the entry could have a new name.
                    panel.reselect();
                }
                if open
                    && naming
                    && let Some(edit) = panel.edit.as_mut()
                {
                    edit.request = None;
                    edit.error = Some(error);
                    panel.sync_draft();
                } else {
                    if open {
                        panel.edit = None;
                        panel.sync_draft();
                    }
                    self.message(&error);
                }
                return None;
            }
        };
        if open && let Some(panel) = &mut self.folder {
            panel.edit = None;
            panel.sync_draft();
            self.refresh_status();
        }
        let panel = self.folder.as_mut()?;
        let Ok(relative) = path.strip_prefix(&panel.root).map(Path::to_path_buf) else {
            return None;
        };
        let parent = relative.parent().map(Path::to_path_buf).unwrap_or_default();
        let (mut intent, mut message) = (None, None);
        match sent {
            Sent::New { directory, .. } => {
                panel.tree.reveal(&relative);
                panel.relist_changed(&parent);
                if directory {
                    panel.set_expanded(&relative, true);
                }
                if attends || server.is_none() {
                    panel.select_path(&relative);
                }
                if attends {
                    // A new file opens in a focused tab; a new folder keeps
                    // the panel focused.
                    self.focus = Some(if directory {
                        Control::FolderTree
                    } else {
                        Control::Content
                    });
                }
                // The editor has opened a file of this computer already.
                if let Some(server) = server {
                    if !attends {
                        let name = tree::display_name(relative.file_name().unwrap_or_default());
                        message = Some(format!("Created {name} on {server}"));
                    } else if !directory {
                        intent = panel.open(&relative).map(Intent::Editor);
                    }
                }
            }
            Sent::Rename { from } => {
                // The user can have gone to another row meanwhile, also to one in
                // the renamed folder. That row is gone after the next steps.
                let selected = match attends || server.is_none() {
                    true => Some(relative.clone()),
                    false => panel
                        .selected
                        .as_deref()
                        .and_then(|selected| tree::rebased(selected, &from, &relative)),
                };
                panel.tree.renamed(&from, &relative);
                panel.tree.reveal(&relative);
                panel.touch();
                panel.relist_changed(&parent);
                // A folder still being listed under its old name is asked
                // for again under the new one.
                panel.request_wanted();
                if let Some(selected) = selected {
                    panel.select_path(&selected);
                }
                if attends {
                    self.focus = Some(Control::FolderTree);
                } else if let Some(server) = server {
                    let [old, new] = [&from, &relative]
                        .map(|path| tree::display_name(path.file_name().unwrap_or_default()));
                    message = Some(format!("Renamed {old} to {new} on {server}"));
                }
            }
        }
        if deferred_menu && self.modal.is_none() && !self.help {
            // `sync_layout` opens it once the renamed or new row is laid out.
            panel.menu_after_entry = true;
        }
        if let Some(message) = message {
            self.message(&message);
        }
        intent
    }

    /// Say what keeps the panel from doing something, when that is a request
    /// that a server has not answered.
    fn folder_waits(&mut self) {
        let waits = self.folder.as_ref().filter(|panel| panel.sent.is_some());
        let text = waits.and_then(|panel| {
            let there = panel.there.as_ref()?;
            let waiting = || waiting_for(&there.server.name);
            Some(panel.not_connected().unwrap_or_else(waiting))
        });
        if let Some(text) = text {
            self.message(&text);
        }
    }

    /// Open the context menu for `target` with its corner at `anchor`.
    fn folder_open_menu(&mut self, target: Option<(PathBuf, Kind)>, anchor: (u16, u16)) {
        if self.folder_root_missing() {
            return;
        }
        if self
            .folder
            .as_ref()
            .is_none_or(|panel| panel.sent.is_some())
        {
            self.folder_waits();
            return;
        }
        let holds_root = self.folder.as_ref().is_some_and(|panel| {
            target
                .as_ref()
                .is_some_and(|(path, _)| panel.holds_root(path))
        });
        self.opener = Some(Control::FolderTree);
        self.modal = Some(Modal::FolderMenu(Menu {
            target,
            anchor,
            holds_root,
        }));
        self.focus = Some(Control::FolderMenuItem(0));
        self.capture = None;
        self.dirty = true;
    }

    /// Open the context menu for the tree target `hit` at `anchor`: a row
    /// (selected first), the name field's entry, or the root for empty space.
    fn folder_menu_at(&mut self, hit: Option<Control>, anchor: (u16, u16)) {
        let Some(panel) = self.folder.as_mut() else {
            return;
        };
        let target = match hit {
            Some(Control::FolderRow(index)) => {
                panel.select(index);
                panel.selected_entry().map(|(path, kind, _)| (path, kind))
            }
            Some(Control::FolderName) => panel.selected_entry().map(|(path, kind, _)| (path, kind)),
            _ => None,
        };
        self.focus = Some(Control::FolderTree);
        self.folder_open_menu(target, anchor);
    }

    /// Any later key press or click supersedes a deferred Shift+F10.
    pub(crate) fn folder_drop_deferred_menu(&mut self) {
        if let Some(panel) = &mut self.folder {
            panel.menu_after_entry = false;
        }
    }

    /// Open a Shift+F10 menu deferred by an outstanding rename or create,
    /// once its answer has arrived and the layout shows the result.
    pub(crate) fn folder_deferred_menu(&mut self, layout: &LayoutSnapshot) {
        // Never open over something that appeared since the answer arrived.
        if self.modal.is_some() || self.help {
            if let Some(panel) = &mut self.folder {
                panel.menu_after_entry = false;
            }
            return;
        }
        if self
            .folder
            .as_ref()
            .is_some_and(|panel| panel.menu_after_entry && panel.sent.is_none())
        {
            self.folder_menu_for_selection(layout);
        }
    }

    /// Where Save As starts for `tab` in a folder session: the opened folder,
    /// unless it is missing, when the caller falls back to the launch directory.
    /// A folder of a server is only for the tabs of its own session. Others can
    /// be on another computer, and so can the tab for a folder of this one.
    pub(crate) fn folder_save_root(&self, tab: Option<TabId>) -> Option<PathBuf> {
        let panel = self.folder.as_ref()?;
        let is_here = |tab: TabId| self.screen.tabs.iter().any(|shown| shown.id == tab);
        let fits = match panel.is_on_server() {
            true => tab.is_some_and(is_here),
            false => self.tab_server(tab).is_none(),
        };
        if !fits {
            return None;
        }
        // The dialog says it of a server's folder that is not there.
        let is_there = panel.there.is_some() || panel.root.is_dir();
        (panel.root_message().is_none() && is_there).then(|| panel.root.clone())
    }

    /// Shift+F10: the menu for the selected row, just below it.
    fn folder_menu_for_selection(&mut self, layout: &LayoutSnapshot) {
        let Some(panel) = self.folder.as_mut() else {
            self.message(NOT_FOLDER);
            return;
        };
        panel.set_collapsed(false);
        if panel.sent.is_some() {
            // Ordinary typing speed can beat the rename or create reply. One
            // that comes after a reconnect is too late.
            panel.menu_after_entry = panel.not_connected().is_none();
            self.folder_waits();
            return;
        }
        panel.menu_after_entry = false;
        // A selection scrolled out of view comes back, so the menu opens
        // beside the row it is for.
        panel.keep_visible();
        let target = panel.selected_entry().map(|(path, kind, _)| (path, kind));
        let (x, y) = layout
            .folder
            .map_or((layout.area.x, layout.area.y), |geometry| {
                let depth = panel
                    .tree
                    .rows()
                    .get(panel.cursor)
                    .map_or(0, |row| row.depth);
                let row = u16::try_from(panel.cursor.saturating_sub(panel.top)).unwrap_or(u16::MAX);
                (
                    geometry.tree.x + row_indent(depth, geometry.tree.width),
                    geometry.tree.y + row.min(geometry.tree.height) + 1,
                )
            });
        self.folder_open_menu(target, (x, y));
    }

    /// Keys while the context menu is open.
    fn folder_menu_command(&mut self, command: Command) -> Option<Intent> {
        let Some(Modal::FolderMenu(menu)) = &self.modal else {
            return None;
        };
        let menu = menu.clone();
        self.dirty = true;
        let current = match self.focus {
            Some(Control::FolderMenuItem(index)) => index,
            _ => 0,
        };
        let step = |forward: bool| {
            let mut index = current;
            for _ in 0..MENU_ITEMS {
                index = if forward {
                    (index + 1) % MENU_ITEMS
                } else {
                    (index + MENU_ITEMS - 1) % MENU_ITEMS
                };
                if menu.enabled(index) {
                    break;
                }
            }
            Some(Control::FolderMenuItem(index))
        };
        match command {
            Command::Move(Movement::Up, _) | Command::FocusPrevious => self.focus = step(false),
            Command::Move(Movement::Down, _) | Command::FocusNext | Command::Tab => {
                self.focus = step(true);
            }
            Command::Move(Movement::Home | Movement::Start, _) => {
                self.focus = Some(Control::FolderMenuItem(0));
            }
            Command::Activate | Command::Newline if menu.enabled(current) => {
                self.modal = None;
                self.opener = None;
                self.focus = Some(Control::FolderTree);
                let target = Some(menu.target);
                match current {
                    0 => self.folder_begin_new(target, false),
                    1 => self.folder_begin_new(target, true),
                    2 => self.folder_begin_rename(target),
                    3 => self.folder_begin_delete(target),
                    _ => return self.folder_refresh(),
                }
            }
            Command::Cancel => {
                self.modal = None;
                self.focus = self.opener.take().or(Some(Control::FolderTree));
            }
            _ => {}
        }
        None
    }

    /// Keys while the name field has focus. Editing keys use the Open
    /// picker's path field bindings; Enter commits and Escape cancels.
    /// Edits and Enter that follow a paste whose text has not come back
    /// from the editor yet are applied after it, in the order typed.
    ///
    /// Returns `None` when the key is not the field's: the caller dispatches
    /// it as usual, so global commands such as Quit still work while naming.
    pub(super) fn folder_name_key(
        &mut self,
        key: crossterm::event::KeyEvent,
    ) -> Option<Option<Intent>> {
        use crate::picker::FieldEdit as Edit;
        let command = self.settings.applied.map.picker_field_command(key);
        let edit = match command {
            Some(Command::Activate | Command::Newline) => {
                // Pasted text is still on its way: commit once it is in.
                if let Some(pending) = &mut self.field_paste
                    && pending.search_field.is_none()
                {
                    pending.submit = true;
                    return Some(None);
                }
                return Some(self.folder_commit());
            }
            Some(Command::Cancel) => {
                self.folder_leave_name();
                // What a server was asked for can not be taken back.
                self.folder_waits();
                return Some(None);
            }
            Some(Command::Move(Movement::Left, _)) => Edit::Left,
            Some(Command::Move(Movement::Right, _)) => Edit::Right,
            Some(Command::Move(Movement::Home | Movement::Start, _)) => Edit::Home,
            Some(Command::Move(Movement::End | Movement::Finish, _)) => Edit::End,
            Some(Command::Backspace | Command::FieldBackspace) => Edit::Backspace,
            Some(Command::Delete) => Edit::Delete,
            Some(Command::SelectAll) => Edit::SelectAll,
            Some(command) => {
                // Any other command leaves the field, as focus leaving the
                // panel does. A name already sent keeps waiting for its answer,
                // unless the user goes to another row.
                let edit = self.folder.as_ref().and_then(|panel| panel.edit.as_ref());
                if matches!(command, Command::Move(..))
                    || edit.is_some_and(|edit| edit.request.is_none())
                {
                    self.folder_leave_name();
                }
                return None;
            }
            None => Edit::Text(crate::input::text(key)?.to_string()),
        };
        // Behind a paste that has not arrived yet, the edit waits its turn.
        self.edit_field(super::FieldEdit::Picker(edit));
        Some(None)
    }

    /// Apply one edit to the name field, unless its request is outstanding.
    pub(super) fn folder_name_edit(&mut self, edit: crate::picker::FieldEdit) -> bool {
        let Some(field) = self
            .folder
            .as_mut()
            .and_then(|panel| panel.edit.as_mut())
            .filter(|edit| edit.request.is_none())
        else {
            self.folder_waits();
            return false;
        };
        match field.field.edit(edit) {
            Ok(()) => {
                self.field_error = None;
                self.dirty = true;
                true
            }
            Err(error) => {
                self.field_message(error);
                false
            }
        }
    }

    /// Handle folder commands and keys while the panel or Folder Options has
    /// focus. `None` leaves the command to the ordinary handlers.
    pub(super) fn folder_command(
        &mut self,
        command: Command,
        layout: &LayoutSnapshot,
    ) -> Option<Option<Intent>> {
        if matches!(self.modal, Some(Modal::FolderOptions)) {
            return Some(self.folder_options_command(command));
        }
        if matches!(self.modal, Some(Modal::FolderMenu(_))) {
            return Some(self.folder_menu_command(command));
        }
        if matches!(self.modal, Some(Modal::FolderDelete(_))) {
            return self.folder_delete_command(command, layout);
        }
        let workspace = self.modal.is_none() && !self.help;
        let global = matches!(
            command,
            Command::ToggleFolderPanel
                | Command::FocusFolderPanel
                | Command::FolderOptions
                | Command::WidenFolderPanel
                | Command::NarrowFolderPanel
                | Command::FolderContextMenu
                | Command::NewFolderFile
                | Command::NewFolderDirectory
                | Command::RenameFolderEntry
                | Command::DeleteFolderEntry
                | Command::RefreshFolderPanel
        );
        if global {
            if !workspace {
                return Some(None);
            }
            let focused = self.folder_focused();
            let Some(panel) = &mut self.folder else {
                self.message(NOT_FOLDER);
                self.dirty = true;
                return Some(None);
            };
            let columns = layout.area.width;
            match command {
                Command::ToggleFolderPanel => {
                    let collapse = !panel.collapsed;
                    panel.set_collapsed(collapse);
                    if collapse && focused {
                        self.focus = Some(Control::Content);
                    }
                }
                Command::FocusFolderPanel => {
                    if focused {
                        self.focus = Some(Control::Content);
                    } else {
                        panel.set_collapsed(false);
                        self.focus = Some(Control::FolderTree);
                    }
                }
                Command::FolderOptions => self.open_folder_options(),
                Command::FolderContextMenu => self.folder_menu_for_selection(layout),
                Command::NewFolderFile => self.folder_begin_new(None, false),
                Command::NewFolderDirectory => self.folder_begin_new(None, true),
                Command::RenameFolderEntry => self.folder_begin_rename(None),
                Command::DeleteFolderEntry => self.folder_begin_delete(None),
                Command::RefreshFolderPanel => return Some(self.folder_refresh()),
                Command::WidenFolderPanel | Command::NarrowFolderPanel => {
                    if let Some(width) = panel.effective_width(columns) {
                        let width = if command == Command::WidenFolderPanel {
                            width.saturating_add(WIDTH_STEP)
                        } else {
                            width.saturating_sub(WIDTH_STEP)
                        };
                        panel.set_width(width, columns);
                    }
                }
                _ => unreachable!("folder commands"),
            }
            self.dirty = true;
            return Some(None);
        }
        if !self.folder_focused() || self.folder.is_none() {
            return None;
        }
        self.dirty = true;
        match command {
            Command::Cancel => {
                self.focus = Some(Control::Content);
                Some(None)
            }
            Command::FocusNext | Command::FocusPrevious | Command::Tab => {
                self.focus = layout.next_folder(self.focus, command == Command::FocusPrevious);
                Some(None)
            }
            // In a window too small to draw the panel. Nothing hidden is pressed.
            Command::Activate | Command::Newline
                if !self.focus.is_some_and(|focus| layout.contains(focus)) =>
            {
                Some(None)
            }
            Command::Activate | Command::Newline => Some(match self.focus {
                Some(Control::FolderTree | Control::FolderRow(_)) => {
                    // The one that was to end the name opens nothing.
                    let ends_name = self.folder.as_mut().is_some_and(Panel::takes_end_of_name);
                    (!ends_name).then(|| self.folder_activate()).flatten()
                }
                Some(Control::FolderOptions) => {
                    self.open_folder_options();
                    None
                }
                Some(Control::FolderRetry) => self.folder_refresh(),
                Some(Control::FolderCollapse) => {
                    if let Some(panel) = &mut self.folder {
                        panel.set_collapsed(true);
                    }
                    self.focus = Some(Control::Content);
                    None
                }
                Some(Control::FolderAction(0)) => {
                    self.folder_begin_new(None, false);
                    None
                }
                Some(Control::FolderAction(1)) => {
                    self.folder_begin_new(None, true);
                    None
                }
                Some(Control::FolderAction(2)) => {
                    self.folder_begin_rename(None);
                    None
                }
                Some(Control::FolderAction(3)) => {
                    self.folder_begin_delete(None);
                    None
                }
                _ => None,
            }),
            Command::Move(movement, _)
                if matches!(
                    self.focus,
                    Some(Control::FolderTree | Control::FolderRow(_))
                ) =>
            {
                self.focus = Some(Control::FolderTree);
                self.folder_move(movement);
                Some(None)
            }
            // Movement on a panel button does nothing; it never reaches
            // the document behind the panel.
            Command::Move(..) => Some(None),
            // Global commands (Save, Quit, Find, …) work as anywhere else.
            _ => None,
        }
    }

    /// Move the selection, or expand and collapse with Right and Left.
    fn folder_move(&mut self, movement: Movement) {
        let Some(panel) = &mut self.folder else {
            return;
        };
        let page = panel.rows_shown.max(1);
        let last = panel.tree.rows().len().saturating_sub(1);
        let index = match movement {
            Movement::Up => panel.cursor.saturating_sub(1),
            Movement::Down => panel.cursor + 1,
            Movement::PageUp => panel.cursor.saturating_sub(page),
            Movement::PageDown => panel.cursor + page,
            Movement::Home | Movement::Start => 0,
            Movement::End | Movement::Finish => last,
            Movement::Right => {
                match panel.selected_entry() {
                    Some((path, Kind::Folder, false)) => panel.set_expanded(&path, true),
                    Some((_, Kind::Folder, true)) => {
                        let depth = panel.tree.rows()[panel.cursor].depth;
                        if panel
                            .tree
                            .rows()
                            .get(panel.cursor + 1)
                            .is_some_and(|row| row.depth > depth)
                        {
                            panel.select(panel.cursor + 1);
                        }
                    }
                    _ => {}
                }
                return;
            }
            Movement::Left => {
                match panel.selected_entry() {
                    Some((path, Kind::Folder, true)) => panel.set_expanded(&path, false),
                    _ => {
                        let depth = panel.tree.rows().get(panel.cursor).map_or(0, |r| r.depth);
                        if depth > 0
                            && let Some(parent) = panel.tree.rows()[..panel.cursor]
                                .iter()
                                .rposition(|row| row.depth < depth)
                        {
                            panel.select(parent);
                        }
                    }
                }
                return;
            }
        };
        panel.select(index.min(last));
    }

    /// Enter or double-click: toggle a folder or open a file.
    fn folder_activate(&mut self) -> Option<Intent> {
        let panel = self.folder.as_mut()?;
        let (path, kind, expanded) = panel.selected_entry()?;
        let name = tree::display_name(path.file_name().unwrap_or_default());
        match panel.selected_mark() {
            Some(Mark::Loop) => {
                self.message(&format!("{name} leads back to a folder above it."));
                return None;
            }
            Some(Mark::Problem(problem)) => {
                let problem = problem.clone();
                self.message(&problem);
                return None;
            }
            _ => {}
        }
        match kind {
            Kind::Folder => {
                panel.set_expanded(&path, !expanded);
                None
            }
            Kind::File => Some(Intent::Editor(panel.open(&path)?)),
            Kind::Special => {
                self.message(&format!("{name} is not a regular file."));
                None
            }
        }
    }

    /// Refresh: list the tree again, or retry a missing root. A panel that
    /// shows nothing because its server is not connected connects it.
    fn folder_refresh(&mut self) -> Option<Intent> {
        let Some(panel) = self.folder.as_mut() else {
            self.message(NOT_FOLDER);
            return None;
        };
        self.dirty = true;
        let waits = panel.there.as_ref().is_some_and(|there| there.waits);
        if waits || panel.unconnected_server().is_some() {
            return Some(Intent::Editor(Action::Reconnect(panel.session)));
        }
        if let Some(message) = panel.not_connected() {
            self.message(&message);
            return None;
        }
        panel.refresh();
        None
    }

    fn open_folder_options(&mut self) {
        if self.folder.is_none() {
            self.message(NOT_FOLDER);
            return;
        }
        self.opener = self.focus;
        self.modal = Some(Modal::FolderOptions);
        self.focus = Some(Control::FolderOptionHidden);
        self.dirty = true;
    }

    /// Keys in Folder Options: move between its controls, toggle, close.
    fn folder_options_command(&mut self, command: Command) -> Option<Intent> {
        const ORDER: [Control; 4] = [
            Control::FolderOptionHidden,
            Control::FolderOptionButtons,
            Control::FolderOptionsRefresh,
            Control::FolderOptionsClose,
        ];
        self.dirty = true;
        let position = ORDER
            .iter()
            .position(|control| Some(*control) == self.focus)
            .unwrap_or(0);
        let step = |forward: bool| {
            let next = if forward {
                (position + 1) % ORDER.len()
            } else {
                (position + ORDER.len() - 1) % ORDER.len()
            };
            Some(ORDER[next])
        };
        match command {
            Command::Move(Movement::Up | Movement::Left, _) | Command::FocusPrevious => {
                self.focus = step(false);
            }
            Command::Move(Movement::Down | Movement::Right, _)
            | Command::FocusNext
            | Command::Tab => {
                self.focus = step(true);
            }
            Command::Activate | Command::Newline => match ORDER[position] {
                Control::FolderOptionHidden => {
                    if let Some(panel) = &mut self.folder {
                        let show = !panel.tree.show_hidden();
                        panel.set_show_hidden(show);
                    }
                }
                Control::FolderOptionButtons => {
                    if let Some(panel) = &mut self.folder {
                        let show = !panel.show_buttons;
                        panel.set_show_buttons(show);
                    }
                }
                Control::FolderOptionsRefresh => return self.folder_refresh(),
                _ => self.close_folder_options(),
            },
            Command::Cancel => self.close_folder_options(),
            _ => {}
        }
        None
    }

    pub(super) fn close_folder_options(&mut self) {
        self.modal = None;
        self.focus = self.opener.take().or(Some(Control::Content));
        self.capture = None;
        self.dirty = true;
    }

    /// The row that the second press of a double-click is on, when the first one
    /// closed the name field and moved the rows: that of the same entry, though
    /// another one is under the pointer now.
    pub(super) fn folder_second_click(
        &self,
        mouse: &MouseEvent,
        layout: &LayoutSnapshot,
    ) -> Option<Control> {
        let panel = self.folder.as_ref()?;
        let press = panel.click.as_ref().filter(|press| press.ends_name)?;
        let is_second = mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && self.modal.is_none()
            && !self.help
            && press.line == mouse.row
            && press.at.elapsed() <= self.click_interval
            && matches!(
                layout.hit(mouse.column, mouse.row),
                Some(Control::FolderRow(_) | Control::FolderTree)
            );
        let entry = press.entry.as_deref().filter(|_| is_second)?;
        panel.tree.index_of(entry).map(Control::FolderRow)
    }

    /// Something came after that press, and the next one stands for itself.
    pub(super) fn folder_forget_first_press(&mut self) {
        if let Some(press) = self.folder.as_mut().and_then(|panel| panel.click.as_mut()) {
            press.ends_name = false;
        }
    }

    /// Pointer input over the panel: rows, the divider and the wheel.
    /// `None` leaves the event to the ordinary handlers (the panel's
    /// buttons use them).
    pub(super) fn folder_pointer(
        &mut self,
        mouse: MouseEvent,
        mut hit: Option<Control>,
        layout: &LayoutSnapshot,
    ) -> Option<Option<Intent>> {
        // A divider drag ends at its release wherever that lands, even with
        // the panel no longer laid out. A release that never arrived (a
        // dialog took it, the terminal lost focus) leaves a drag that is
        // over by the next press at the latest.
        let ended = matches!(
            mouse.kind,
            MouseEventKind::Up(MouseButton::Left) | MouseEventKind::Down(_)
        ) && self
            .folder
            .as_mut()
            .is_some_and(|panel| std::mem::take(&mut panel.dragging));
        let mut ends_name = false;
        let geometry = layout.folder.as_ref()?;
        if ended && mouse.kind == MouseEventKind::Up(MouseButton::Left) {
            self.dirty = true;
            return Some(None);
        }
        // A press that started elsewhere (a document selection drag, a
        // button) ends through the ordinary handlers wherever it is released.
        if self
            .capture
            .is_some_and(|capture| !Self::folder_control(capture.control))
            && matches!(mouse.kind, MouseEventKind::Drag(_) | MouseEventKind::Up(_))
        {
            return None;
        }
        let guarded = self.guard_request.is_some();
        let tree_hit = matches!(
            hit,
            Some(Control::FolderRow(_) | Control::FolderTree | Control::FolderName)
        );
        // Right-click: the press opens the context menu at the pointer, as
        // native menus do, so a terminal that reports the release late (after
        // pointer motion) or not at all still gets it. A press that ends a
        // name edit by sending it only does that: the menu would wait for the
        // answer, so a second right-click opens it. The release does nothing.
        // Elsewhere in the panel the right button does nothing; outside the
        // panel the ordinary handlers ignore it.
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Right) => {
                if !tree_hit || guarded {
                    return None;
                }
                let (intent, hit) = self.folder_end_edit_at(hit);
                self.dirty = true;
                if intent.is_some() {
                    return Some(intent);
                }
                self.folder_menu_at(hit, (mouse.column, mouse.row));
                return Some(None);
            }
            MouseEventKind::Up(MouseButton::Right) => {
                return tree_hit.then_some(None);
            }
            MouseEventKind::Down(MouseButton::Left) if hit == Some(Control::FolderName) => {
                let start = self
                    .folder
                    .as_ref()
                    .and_then(|panel| panel.edit.as_ref())
                    .map(|edit| {
                        edit.field.scroll(usize::from(
                            layout
                                .target_area(Control::FolderName)
                                .map_or(1, |rect| rect.width),
                        ))
                    });
                if let (Some(start), Some(rect), Some(edit)) = (
                    start,
                    layout.target_area(Control::FolderName),
                    self.folder.as_ref().and_then(|panel| panel.edit.as_ref()),
                ) {
                    let offset = edit
                        .field
                        .hit(start, usize::from(mouse.column.saturating_sub(rect.x)));
                    self.focus = Some(Control::FolderName);
                    self.folder_name_edit(crate::picker::FieldEdit::Click(offset));
                }
                self.capture = None;
                self.dirty = true;
                return Some(None);
            }
            MouseEventKind::Down(MouseButton::Left)
                if hit.is_some_and(Self::folder_control)
                    && self
                        .folder
                        .as_ref()
                        .is_some_and(|panel| panel.edit.is_some()) =>
            {
                // A click elsewhere in the panel ends the edit: a valid name
                // is kept, an invalid one dropped.
                let (intent, moved) = self.folder_end_edit_at(hit);
                if intent.is_some()
                    || self
                        .folder
                        .as_ref()
                        .is_some_and(|panel| panel.edit.is_some())
                {
                    self.capture = None;
                    self.dirty = true;
                    return Some(intent);
                }
                ends_name = true;
                hit = moved;
            }
            _ => {}
        }
        let panel = self.folder.as_mut()?;
        let interval = self.click_interval;
        let point = (mouse.column, mouse.row).into();
        match mouse.kind {
            MouseEventKind::Drag(MouseButton::Left) if panel.dragging => {
                let width = mouse.column.saturating_sub(layout.area.x);
                panel.set_width(width, layout.area.width);
                self.dirty = true;
                return Some(None);
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                if geometry.panel.contains(point)
                    && !layout
                        .search_bounds()
                        .is_some_and(|window| window.contains(point)) =>
            {
                // Over the collapsed strip there is no tree to scroll.
                if !geometry.collapsed {
                    panel.scroll(mouse.kind == MouseEventKind::ScrollDown, WHEEL_ROWS);
                    self.dirty = true;
                }
                return Some(None);
            }
            // While a save or quit confirmation is pending, the panel
            // neither opens files nor changes the tree.
            MouseEventKind::Down(MouseButton::Left)
                if guarded
                    && matches!(
                        hit,
                        Some(Control::FolderRow(_) | Control::FolderTree | Control::FolderDivider)
                    ) =>
            {
                return Some(None);
            }
            MouseEventKind::Down(MouseButton::Left) => {}
            MouseEventKind::Up(MouseButton::Left)
                if matches!(
                    hit,
                    Some(Control::FolderRow(_) | Control::FolderTree | Control::FolderDivider)
                ) =>
            {
                return Some(None);
            }
            _ => return None,
        }
        match hit {
            Some(Control::FolderDivider) => {
                panel.dragging = true;
                self.capture = None;
                self.dirty = true;
                Some(None)
            }
            Some(Control::FolderTree) => {
                panel.click = None;
                self.capture = None;
                self.focus = Some(Control::FolderTree);
                self.dirty = true;
                Some(None)
            }
            Some(Control::FolderRow(index)) => {
                self.capture = None;
                self.focus = Some(Control::FolderTree);
                self.dirty = true;
                let Some(row) = panel.tree.rows().get(index).cloned() else {
                    return Some(None);
                };
                panel.select(index);
                let indicator = geometry.tree.x + row_indent(row.depth, geometry.tree.width);
                if let RowKind::Entry {
                    path,
                    kind: Kind::Folder,
                    expanded,
                    ..
                } = &row.kind
                    && mouse.column == indicator
                {
                    panel.click = None;
                    panel.set_expanded(path, !expanded);
                    return Some(None);
                }
                let now = Instant::now();
                let entry = row.path().map(Path::to_path_buf);
                let double = panel.click.as_ref().is_some_and(|press| {
                    press.index == index
                        && press.entry == entry
                        && press.line == mouse.row
                        && now.duration_since(press.at) <= interval
                });
                if double {
                    panel.click = None;
                    return Some(self.folder_activate());
                }
                panel.click = Some(Press {
                    index,
                    entry,
                    line: mouse.row,
                    at: now,
                    ends_name,
                });
                Some(None)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        editor::{
            TabSummary,
            shared::{Confirmed, Identity},
        },
        input::Input,
        settings::Context,
    };
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::{
        Terminal,
        backend::TestBackend,
        buffer::Buffer,
        layout::Rect,
        style::{Color, Modifier},
    };
    use std::fs;

    /// `src/` (`main.rs`, `lib/`), `docs/`, `.env`, `README.md`, `b.txt`.
    fn fixture() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("src/lib")).unwrap();
        fs::create_dir(root.path().join("docs")).unwrap();
        for file in [
            "src/main.rs",
            "src/lib/mod.rs",
            ".env",
            "README.md",
            "b.txt",
        ] {
            fs::write(root.path().join(file), "x").unwrap();
        }
        root
    }

    fn row(root: &Path, panel: Option<FolderPanel>) -> SessionRow {
        SessionRow {
            id: Id::fresh().unwrap(),
            membership: 1,
            label: "project".into(),
            name: Some("project".into()),
            default: false,
            folder: Some(root.to_path_buf()),
            folder_error: None,
            server: None,
            waits: false,
            kept: 0,
            panel: Some(panel.unwrap_or_default()),
        }
    }

    /// The `(session, collapsed)` of each panel save in `intent`.
    fn panel_saves(intent: Option<Intent>) -> Vec<(Id, bool)> {
        let intents = match intent {
            None => Vec::new(),
            Some(Intent::Sequence(intents)) => intents,
            Some(intent) => vec![intent],
        };
        intents
            .into_iter()
            .filter_map(|intent| match intent {
                Intent::Editor(Action::SaveFolderPanel(id, state)) => Some((id, state.collapsed)),
                _ => None,
            })
            .collect()
    }

    /// A panel's unsaved state is saved as the window leaves its session.
    /// When the busy editor queue refuses that save, it waits and is
    /// offered again after the save delay, still for the session that was
    /// left; the panel of the session now attached is not marked unsaved
    /// in its place.
    #[test]
    fn a_refused_parting_save_is_offered_again_for_its_session() {
        let root = fixture();
        let other = fixture();
        let mut app = folder_app(root.path(), None);
        let left = app.folder.as_ref().unwrap().session;
        app.folder.as_mut().unwrap().set_collapsed(true);
        app.screen.session = Some(row(other.path(), None));
        assert_eq!(panel_saves(app.folder_tick(Duration::ZERO)), [(left, true)]);
        assert_ne!(app.folder.as_ref().unwrap().session, left);
        // The queue refused it.
        app.folder_tick_refused();
        assert_eq!(panel_saves(app.folder_tick(Duration::ZERO)), []);
        assert!(
            app.folder_flush().is_none(),
            "the new panel was marked unsaved"
        );
        assert_eq!(panel_saves(app.folder_tick(SAVE_DELAY)), [(left, true)]);
        // Accepted this time: it is not offered again.
        assert_eq!(panel_saves(app.folder_tick(SAVE_DELAY * 3)), []);

        // A refused save of the attached panel still marks that panel.
        let current = app.folder.as_ref().unwrap().session;
        app.folder.as_mut().unwrap().set_collapsed(true);
        assert_eq!(panel_saves(app.folder_tick(SAVE_DELAY * 3)), []);
        assert_eq!(
            panel_saves(app.folder_tick(SAVE_DELAY * 4)),
            [(current, true)]
        );
        app.folder_tick_refused();
        assert_eq!(app.folder_flush().map(|_| ()), Some(()));
    }

    /// Request ids are not reused when the window's panel is replaced: an
    /// answer for a delete started in the panel that was left (the editor
    /// goes on with it) must not be taken for the new panel's delete.
    #[test]
    fn request_ids_are_not_reused_across_panels() {
        let root = fixture();
        let other = fixture();
        let confirm_delete = |app: &mut AppState, entry: &str| {
            select_entry(app, entry);
            let (layout, _) = frame(app, 120, 24);
            key(app, &layout, KeyCode::Delete, KeyModifiers::NONE);
            wait_ready(app);
            let (layout, _) = frame(app, 120, 24);
            app.focus = Some(Control::FolderDeleteConfirm);
            let request = sent_delete(key(app, &layout, KeyCode::Enter, KeyModifiers::NONE));
            app.event(crate::editor::Event::FolderDelete(
                request.id,
                DeleteReply::Started,
            ));
            request
        };
        let mut app = folder_app(root.path(), None);
        let first = confirm_delete(&mut app, "src");
        // An ordinary session in between has no panel to carry the count.
        let mut plain = row(root.path(), None);
        plain.folder = None;
        plain.panel = None;
        app.screen.session = Some(plain);
        app.folder_tick(Duration::ZERO);
        app.screen.session = Some(row(other.path(), None));
        settle(&mut app);
        let second = confirm_delete(&mut app, "b.txt");
        assert_ne!(first.id, second.id, "two running deletes share an id");
        // The first delete's result does not end the second.
        app.event(crate::editor::Event::FolderDelete(
            first.id,
            DeleteReply::Done(Err("Could not delete src: Permission denied".into())),
        ));
        assert!(app.folder.as_ref().unwrap().deleting.is_some());
        assert!(!app.status.text().contains("src"), "{}", app.status.text());
    }

    /// An idle window in an ordinary session is not redrawn on every tick;
    /// attaching another session still rebuilds the panel once.
    #[test]
    fn ordinary_sessions_do_not_redraw_every_tick() {
        let root = tempfile::tempdir().unwrap();
        let mut app = AppState::new();
        let mut plain = row(root.path(), None);
        plain.folder = None;
        plain.panel = None;
        app.screen.session = Some(plain);
        app.folder_tick(Duration::ZERO);
        assert!(app.folder.is_none());
        app.dirty = false;
        app.folder_tick(Duration::ZERO);
        assert!(!app.dirty, "an idle tick redrew the screen");

        app.screen.session = Some(row(root.path(), None));
        app.folder_tick(Duration::ZERO);
        assert!(app.folder.is_some());
        assert!(app.dirty);
    }

    /// For a panel whose lister stays the one for this computer.
    fn there() -> There {
        There {
            server: Server::picked("web1", crate::ssh::address::Kind::Target),
            hold: None,
            standing: Standing::Connected,
            waits: false,
        }
    }

    /// A window attached to a folder session for `root`, with one open tab,
    /// its listings finished.
    fn folder_app(root: &Path, panel: Option<FolderPanel>) -> AppState {
        let mut app = AppState::new();
        app.screen.session = Some(row(root, panel));
        app.screen.tabs = vec![TabSummary::sample(TabId(1), "README.md")].into();
        app.screen.tab = Some(TabId(1));
        app.screen.path = Some(root.join("README.md"));
        app.screen.loading = false;
        settle(&mut app);
        app
    }

    /// Run the panel until no listing is outstanding.
    fn settle(app: &mut AppState) {
        let deadline = crate::test_support::deadline();
        loop {
            app.folder_tick(Duration::ZERO);
            let loading = app.folder.as_ref().is_some_and(|panel| {
                panel
                    .tree
                    .rows()
                    .iter()
                    .any(|row| row.kind == RowKind::Loading)
            });
            if !loading {
                return;
            }
            assert!(Instant::now() < deadline, "listing did not finish");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn frame(app: &mut AppState, width: u16, height: u16) -> (LayoutSnapshot, Buffer) {
        let area = Rect::new(0, 0, width, height);
        let layout = LayoutSnapshot::for_app(area, app, 1);
        app.sync_layout(&layout);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| crate::ui::render(frame, app, &layout))
            .unwrap();
        (layout, terminal.backend().buffer().clone())
    }

    fn line(buffer: &Buffer, y: u16, width: u16) -> String {
        (0..width).map(|x| buffer[(x, y)].symbol()).collect()
    }

    fn labels(app: &AppState) -> Vec<String> {
        app.folder
            .as_ref()
            .unwrap()
            .tree
            .rows()
            .iter()
            .map(|row| format!("{}{}", "  ".repeat(row.depth), row.label()))
            .collect()
    }

    fn key(
        app: &mut AppState,
        layout: &LayoutSnapshot,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> Option<Intent> {
        app.input(Input::Key(KeyEvent::new(code, modifiers)), layout)
    }

    fn mouse(
        app: &mut AppState,
        layout: &LayoutSnapshot,
        kind: MouseEventKind,
        column: u16,
        row: u16,
    ) -> Option<Intent> {
        app.input(
            Input::Pointer(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }),
            layout,
        )
    }

    fn press(app: &mut AppState, layout: &LayoutSnapshot, column: u16, row: u16) -> Option<Intent> {
        let down = mouse(
            app,
            layout,
            MouseEventKind::Down(MouseButton::Left),
            column,
            row,
        );
        let up = mouse(
            app,
            layout,
            MouseEventKind::Up(MouseButton::Left),
            column,
            row,
        );
        down.or(up)
    }

    fn row_y(layout: &LayoutSnapshot, index: usize) -> u16 {
        layout
            .target_area(Control::FolderRow(index))
            .expect("visible row")
            .y
    }

    fn selected(app: &AppState) -> String {
        let panel = app.folder.as_ref().unwrap();
        panel.tree.rows()[panel.cursor].label()
    }

    /// Light and dark terminal themes: the rules, the panel divider and the
    /// status row keep the terminal's own colors, and a focused control shows
    /// as bold reverse video instead of a fixed accent color, which can
    /// vanish against a light background.
    #[test]
    fn chrome_and_focus_read_on_any_terminal_theme() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, buffer) = frame(&mut app, 80, 24);
        let divider = layout.folder.and_then(|folder| folder.divider).unwrap();
        let mut cells: Vec<(u16, u16)> = (0..80).flat_map(|x| [(x, 1), (x, 22), (x, 23)]).collect();
        // The divider, apart from its orange collapse tab.
        let tab = divider.y + divider.height / 2;
        cells.extend(
            (divider.y..divider.bottom())
                .filter(|&y| y != tab)
                .map(|y| (divider.x, y)),
        );
        for (x, y) in cells {
            let cell = &buffer[(x, y)];
            assert_eq!(
                (cell.fg, cell.bg),
                (Color::Reset, Color::Reset),
                "cell {x},{y}"
            );
        }
        for control in [Control::FolderAction(2), Control::FolderOptions] {
            app.focus = Some(control);
            let (layout, buffer) = frame(&mut app, 80, 24);
            let rect = layout.target_area(control).unwrap();
            let cell = &buffer[(rect.x, rect.y)];
            assert_eq!(cell.symbol(), ">", "{control:?}");
            assert!(
                cell.modifier.contains(Modifier::REVERSED | Modifier::BOLD),
                "{control:?}"
            );
            assert_eq!(
                (cell.fg, cell.bg),
                (Color::Reset, Color::Reset),
                "{control:?}"
            );
        }
    }

    /// P1. The panel takes the left columns; the document, its pointer
    /// target, Find and the welcome actions use what is left.
    #[test]
    fn layout_reserves_the_panel_columns_at_each_size() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        for (width, height, panel) in [(40, 8, 12), (80, 24, 20), (200, 50, 30)] {
            let (layout, buffer) = frame(&mut app, width, height);
            let folder = layout.folder.expect("panel shown");
            assert_eq!(folder.panel.width, panel, "{width}x{height}");
            assert_eq!(folder.panel.y, 2);
            assert_eq!(folder.panel.bottom(), height - 2);
            let content = layout.content();
            // The divider, a blank gutter column, then the document.
            assert_eq!((content.x, content.width), (panel + 2, width - panel - 2));
            assert_eq!(buffer[(panel + 1, 3)].symbol(), " ", "gutter");
            assert_eq!(layout.target_area(Control::Content), Some(content));
            assert_eq!(buffer[(panel, 3)].symbol(), "│", "divider");
            if width >= 80 {
                let name = folder::base_name(root.path());
                let header = line(&buffer, 2, width);
                assert!(header.starts_with(&name), "{header}");
                assert!(header.contains("[⚙]│"), "{header}");
            }
            assert!(
                line(&buffer, 3, width).starts_with("[+File] "),
                "{}",
                line(&buffer, 3, width)
            );
            assert!(
                line(&buffer, 4, width).starts_with("> docs"),
                "{}",
                line(&buffer, 4, width)
            );
            assert!(content.width >= width / 2 && content.width >= MIN_DOCUMENT);
        }
        // Find stays right of the panel when the document has room for it.
        app.search.open = true;
        let (layout, _) = frame(&mut app, 120, 30);
        let window = layout.search_bounds().unwrap();
        assert!(window.x >= layout.content().x);
        app.search.open = false;
        // The welcome actions start inside the document.
        app.screen.tab = None;
        app.screen.tabs = Vec::new().into();
        let (layout, _) = frame(&mut app, 80, 24);
        assert_eq!(
            layout.target_area(Control::WelcomeOpen).unwrap().x,
            layout.content().x + 2
        );
        // Collapsed: a one-column strip, then a blank column. A two-cell
        // orange tab, a space then `›`, sits across both at the middle row;
        // the strip and both tab cells reopen the panel.
        app.folder.as_mut().unwrap().set_collapsed(true);
        let (layout, buffer) = frame(&mut app, 80, 24);
        assert_eq!(layout.content().x, 2);
        let strip = layout.folder.unwrap().panel;
        let middle = strip.y + strip.height / 2;
        for (x, symbol) in [(0, " "), (1, "›")] {
            let cell = &buffer[(x, middle)];
            assert_eq!(cell.symbol(), symbol);
            assert_eq!(cell.bg, crate::ui::ACCENT_ORANGE);
            assert!(cell.modifier.contains(Modifier::BOLD));
        }
        assert_eq!(buffer[(0, strip.y)].symbol(), "│", "one tab only");
        assert_eq!(layout.hit(0, 10), Some(Control::FolderExpand));
        assert_eq!(layout.hit(1, middle), Some(Control::FolderExpand));
        assert_eq!(layout.hit(1, middle + 1), None, "the gutter");
        // Sessions without a folder are unchanged.
        let mut plain = AppState::new();
        plain.screen.session = Some(SessionRow {
            folder: None,
            panel: None,
            ..row(root.path(), None)
        });
        plain.folder_tick(Duration::ZERO);
        let (layout, _) = frame(&mut plain, 80, 24);
        assert!(layout.folder.is_none());
        assert_eq!(layout.content().x, 0);
    }

    /// The open panel's collapse control is a two-cell orange tab at the
    /// panel's middle row: a blank in the panel's last column, then `‹` on
    /// the divider, in line with its line. The gutter stays uncolored, the
    /// header keeps only Folder Options, the rest of the divider still
    /// resizes, the tab wins over a tree row under it, and a focused tab is
    /// reverse video.
    #[test]
    fn the_collapse_tab_sits_on_the_divider() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, buffer) = frame(&mut app, 80, 24);
        let folder = layout.folder.unwrap();
        let divider = folder.divider.unwrap();
        let middle = divider.y + divider.height / 2;
        assert_eq!(
            layout.target_area(Control::FolderCollapse),
            Some(Rect::new(divider.x - 1, middle, 2, 1))
        );
        for (x, symbol) in [(divider.x - 1, " "), (divider.x, "‹")] {
            let cell = &buffer[(x, middle)];
            assert_eq!(cell.symbol(), symbol);
            assert_eq!(cell.bg, crate::ui::ACCENT_ORANGE);
            assert!(cell.modifier.contains(Modifier::BOLD));
            assert_eq!(layout.hit(x, middle), Some(Control::FolderCollapse));
        }
        let gutter = &buffer[(divider.x + 1, middle)];
        assert_eq!(gutter.bg, Color::Reset, "the gutter stays uncolored");
        assert_eq!(layout.hit(divider.x + 1, middle), None);
        for y in [divider.y, middle - 1, middle + 1, divider.bottom() - 1] {
            assert_eq!(layout.hit(divider.x, y), Some(Control::FolderDivider));
            assert_eq!(buffer[(divider.x, y)].symbol(), "│");
        }
        assert!(!line(&buffer, folder.panel.y, 80).contains('‹'));
        let options = layout.target_area(Control::FolderOptions).unwrap();
        assert_eq!(options.right(), folder.panel.right());
        app.focus = Some(Control::FolderCollapse);
        let (_, buffer) = frame(&mut app, 80, 24);
        assert!(
            buffer[(divider.x, middle)]
                .modifier
                .contains(Modifier::REVERSED)
        );
        // In a short window a tree row runs under the tab: the tab is drawn
        // over the row's last cell and takes the click there.
        app.focus = Some(Control::FolderTree);
        let (layout, buffer) = frame(&mut app, 80, 12);
        let divider = layout.folder.unwrap().divider.unwrap();
        let middle = divider.y + divider.height / 2;
        assert!(matches!(
            layout.hit(divider.x - 2, middle),
            Some(Control::FolderRow(_))
        ));
        assert_eq!(
            layout.hit(divider.x - 1, middle),
            Some(Control::FolderCollapse)
        );
        assert_eq!(buffer[(divider.x - 1, middle)].bg, crate::ui::ACCENT_ORANGE);
        // Tab still visits Folder Options, the tab, then the action row.
        app.focus = Some(Control::FolderOptions);
        key(&mut app, &layout, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(app.focus, Some(Control::FolderCollapse));
        key(&mut app, &layout, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(app.focus, Some(Control::FolderAction(0)));
    }

    /// Clicking a row while an empty or invalid name field is open cancels
    /// the field, which removes its rows; the click must still act on the
    /// row that was clicked, by left click, right click and on a folder's
    /// indicator, and the last row is still a row.
    #[test]
    fn a_click_that_cancels_a_name_acts_on_the_clicked_row() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let drawn = |buffer: &Buffer, text: &str| {
            (0..24)
                .find(|&y| line(buffer, y, 20).trim_end() == text)
                .unwrap_or_else(|| panic!("{text} is not drawn"))
        };
        // Left click on `b.txt`.
        select_entry(&mut app, "b.txt");
        let (layout, _) = frame(&mut app, 80, 24);
        app.input(Input::Command(Command::NewFolderFile), &layout);
        let (layout, buffer) = frame(&mut app, 80, 24);
        press(&mut app, &layout, 4, drawn(&buffer, "- b.txt"));
        assert!(draft(&app).is_none());
        assert_eq!(selected(&app), "b.txt", "left click");
        // Right click on `b.txt`: the menu is for it.
        select_entry(&mut app, "b.txt");
        let (layout, _) = frame(&mut app, 80, 24);
        app.input(Input::Command(Command::NewFolderFile), &layout);
        let (layout, buffer) = frame(&mut app, 80, 24);
        right_click(&mut app, &layout, 4, drawn(&buffer, "- b.txt"));
        assert_eq!(
            menu(&app).target.map(|(path, _)| path),
            Some(PathBuf::from("b.txt")),
            "right click"
        );
        app.modal = None;
        // A click on the `>` of `docs` expands `docs`.
        select_entry(&mut app, "b.txt");
        let (layout, _) = frame(&mut app, 80, 24);
        app.input(Input::Command(Command::NewFolderFile), &layout);
        let (layout, buffer) = frame(&mut app, 80, 24);
        press(&mut app, &layout, 0, drawn(&buffer, "> docs"));
        settle(&mut app);
        assert!(
            app.folder
                .as_ref()
                .unwrap()
                .tree
                .is_expanded(Path::new("docs")),
            "indicator click: {:?}",
            labels(&app)
        );
        // The last row, whose old index is past the end once the field's
        // row is gone, and a Rename's error row, which also moves the rows
        // below it.
        select_entry(&mut app, "b.txt");
        let (layout, _) = frame(&mut app, 80, 24);
        app.input(Input::Command(Command::RenameFolderEntry), &layout);
        key(&mut app, &layout, KeyCode::Char('a'), KeyModifiers::CONTROL);
        key(&mut app, &layout, KeyCode::Backspace, KeyModifiers::NONE);
        key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        assert!(draft(&app).is_some_and(|(.., error)| error.is_some()));
        let (layout, buffer) = frame(&mut app, 80, 24);
        press(&mut app, &layout, 4, drawn(&buffer, "- README.md"));
        assert!(draft(&app).is_none());
        assert_eq!(selected(&app), "README.md", "last row");
        assert_eq!(app.focus, Some(Control::FolderTree));
        assert!(app.capture.is_none());
    }

    /// Cancelling New File returns the selection to the entry that was
    /// selected, so the highlight and the next Delete agree on it. The same
    /// holds when a request already sent fails after focus left the field.
    #[test]
    fn cancelling_a_new_name_restores_the_selection() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        select_entry(&mut app, "b.txt");
        let (layout, _) = frame(&mut app, 80, 24);
        app.input(Input::Command(Command::NewFolderFile), &layout);
        let (layout, _) = frame(&mut app, 80, 24);
        key(&mut app, &layout, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(selected(&app), "b.txt");
        let (layout, _) = frame(&mut app, 80, 24);
        key(&mut app, &layout, KeyCode::Delete, KeyModifiers::NONE);
        assert_eq!(delete_dialog(&app).name, "b.txt");
        app.modal = None;

        // A refused create whose field lost focus closes the field too.
        select_entry(&mut app, "b.txt");
        let (layout, _) = frame(&mut app, 80, 24);
        app.input(Input::Command(Command::NewFolderFile), &layout);
        let (layout, _) = frame(&mut app, 80, 24);
        type_text(&mut app, &layout, "new.txt");
        let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        let Some(Intent::Editor(Action::FolderEntry(request))) = intent else {
            panic!("expected a create request: {intent:?}");
        };
        app.focus = Some(Control::Content);
        app.event(crate::editor::Event::FolderEntry(
            request.id,
            Err("Permission denied".into()),
        ));
        assert!(draft(&app).is_none());
        assert_eq!(selected(&app), "b.txt", "after a refused request");
    }

    /// The panel waits for the answer of a server. On the way to another session
    /// it is still there, but only for a moment: then the answer stands in the
    /// status row, too.
    #[test]
    fn an_answer_on_the_way_to_another_session_is_told() {
        let root = fixture();
        let told = "Renamed b.txt to c.txt on web1";
        for (switches, is_other, is_told) in [
            (false, false, false),
            (true, false, true),
            (false, true, true),
        ] {
            let mut app = folder_app(root.path(), None);
            app.folder.as_mut().unwrap().there = Some(there());
            select_entry(&mut app, "b.txt");
            let (layout, _) = frame(&mut app, 80, 24);
            app.input(Input::Command(Command::RenameFolderEntry), &layout);
            let (layout, _) = frame(&mut app, 80, 24);
            type_text(&mut app, &layout, "2");
            let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
            let Some(Intent::Editor(Action::FolderEntry(request))) = intent else {
                panic!("expected a rename request: {intent:?}");
            };
            assert_eq!(app.focus, Some(Control::FolderName));
            app.switching = switches.then_some(u64::MAX);
            if is_other {
                app.screen.session.as_mut().unwrap().id = Id::fresh().unwrap();
            }
            let answer = ServerAnswer {
                id: request.id,
                result: Ok(root.path().join("c.txt")),
                told: told.into(),
                was_lost: false,
            };
            app.event(crate::editor::Event::FolderEntryOnServer(answer));
            assert_eq!(app.status.text() == told, is_told, "{switches} {is_other}");
        }
    }

    /// The answer to a rename is out, and the panel says why it does nothing. It
    /// waits for the server only when ede tries to reach it.
    #[test]
    fn the_panel_says_what_it_waits_for() {
        let root = fixture();
        for (standing, text) in [
            (Standing::Connected, "Waiting for web1…"),
            (Standing::NotConnected, "Not connected to web1"),
        ] {
            for command in [
                Command::NewFolderFile,
                Command::DeleteFolderEntry,
                Command::FolderContextMenu,
            ] {
                let mut app = folder_app(root.path(), None);
                let panel = app.folder.as_mut().unwrap();
                let there = there();
                panel.there = Some(There { standing, ..there });
                let from = "b.txt".into();
                panel.sent = Some((7, Sent::Rename { from }));
                select_entry(&mut app, "b.txt");
                let (layout, _) = frame(&mut app, 80, 24);
                app.input(Input::Command(command), &layout);
                assert_eq!(app.status.text(), text, "{command:?}");
                assert!(app.modal.is_none());
                let comes_later = app.folder.as_ref().unwrap().menu_after_entry;
                let is_menu = command == Command::FolderContextMenu;
                assert_eq!(comes_later, is_menu && standing == Standing::Connected);
            }
        }
    }

    /// Why a server refuses a name stands below the field as long as the user is
    /// there, and only there.
    #[test]
    fn a_refused_name_is_told_once() {
        let root = fixture();
        let taken = "new.txt already exists.";
        for is_there in [true, false] {
            let mut app = folder_app(root.path(), None);
            app.folder.as_mut().unwrap().there = Some(there());
            let (layout, _) = frame(&mut app, 80, 24);
            app.input(Input::Command(Command::NewFolderFile), &layout);
            let (layout, _) = frame(&mut app, 80, 24);
            type_text(&mut app, &layout, "new.txt");
            let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
            let Some(Intent::Editor(Action::FolderEntry(request))) = intent else {
                panic!("expected a create request: {intent:?}");
            };
            if !is_there {
                app.focus = Some(Control::Content);
            }
            let answer = ServerAnswer {
                id: request.id,
                result: Err(taken.into()),
                told: taken.into(),
                was_lost: false,
            };
            app.event(crate::editor::Event::FolderEntryOnServer(answer));
            let edit = app.folder.as_ref().unwrap().edit.as_ref();
            let below = edit.and_then(|edit| edit.error.as_deref());
            assert_eq!(below, is_there.then_some(taken));
            assert_eq!(app.status.text() == taken, !is_there);
        }
    }

    /// The folder session is closed by another window while the context
    /// menu or the Delete confirmation is open: both belong to the panel
    /// that is gone, so they close with it. A confirmation that still meets
    /// a missing panel closes instead of waiting for an answer to a request
    /// that was never sent, which nothing could dismiss.
    #[test]
    fn panel_dialogs_close_when_the_session_goes_away() {
        let root = fixture();
        let leave = |app: &mut AppState| {
            // A peer closed the session: this window fell back to `default`.
            let mut plain = row(root.path(), None);
            plain.folder = None;
            plain.panel = None;
            app.screen.session = Some(plain);
            app.folder_tick(Duration::ZERO);
            assert!(app.folder.is_none());
        };
        let mut app = folder_app(root.path(), None);
        select_entry(&mut app, "b.txt");
        let (layout, _) = frame(&mut app, 120, 24);
        key(&mut app, &layout, KeyCode::Delete, KeyModifiers::NONE);
        wait_ready(&mut app);
        leave(&mut app);
        assert!(app.modal.is_none(), "{:?}", app.modal);
        assert_eq!(app.focus, Some(Control::Content));
        assert!(app.opener.is_none() && app.capture.is_none());

        let mut app = folder_app(root.path(), None);
        select_entry(&mut app, "b.txt");
        let (layout, _) = frame(&mut app, 120, 24);
        key(&mut app, &layout, KeyCode::F(10), KeyModifiers::SHIFT);
        assert!(matches!(app.modal, Some(Modal::FolderMenu(_))));
        leave(&mut app);
        assert!(app.modal.is_none(), "{:?}", app.modal);
        assert_eq!(app.focus, Some(Control::Content));

        // Confirming with the panel already gone sends nothing and closes.
        let mut app = folder_app(root.path(), None);
        select_entry(&mut app, "b.txt");
        let (layout, _) = frame(&mut app, 120, 24);
        key(&mut app, &layout, KeyCode::Delete, KeyModifiers::NONE);
        wait_ready(&mut app);
        app.folder = None;
        let (layout, _) = frame(&mut app, 120, 24);
        app.focus = Some(Control::FolderDeleteConfirm);
        assert!(key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE).is_none());
        assert!(app.modal.is_none(), "{:?}", app.modal);
    }

    /// A divider drag whose release never reaches the panel must not stay
    /// armed, or a later press on a row followed by pointer motion would
    /// resize the panel. It ends when the terminal loses focus, when Help
    /// or a dialog opens over it, and at the latest with the next press.
    #[test]
    fn a_lost_release_does_not_leave_the_divider_armed() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 24);
        let divider = layout.folder.unwrap().divider.unwrap();
        let grab = |app: &mut AppState, layout: &LayoutSnapshot| {
            mouse(
                app,
                layout,
                MouseEventKind::Down(MouseButton::Left),
                divider.x,
                divider.y,
            );
            assert!(app.folder.as_ref().unwrap().dragging);
        };
        let width = |app: &AppState| app.folder.as_ref().unwrap().effective_width(80);
        let before = width(&app);
        let y = row_y(&layout, 0);
        let drag = MouseEventKind::Drag(MouseButton::Left);

        // The terminal loses focus mid-drag.
        grab(&mut app, &layout);
        app.input(Input::FocusLost, &layout);
        mouse(&mut app, &layout, drag, 14, y);
        assert_eq!(width(&app), before, "after losing focus");

        // Help opens mid-drag and takes the release; the next press on a
        // row is a press on that row.
        grab(&mut app, &layout);
        key(&mut app, &layout, KeyCode::F(1), KeyModifiers::NONE);
        assert!(app.help);
        let (help, _) = frame(&mut app, 80, 24);
        mouse(
            &mut app,
            &help,
            MouseEventKind::Up(MouseButton::Left),
            40,
            10,
        );
        key(&mut app, &help, KeyCode::Esc, KeyModifiers::NONE);
        assert!(!app.help);
        let (layout, _) = frame(&mut app, 80, 24);
        mouse(
            &mut app,
            &layout,
            MouseEventKind::Down(MouseButton::Left),
            3,
            y,
        );
        mouse(&mut app, &layout, drag, 14, y);
        assert_eq!(width(&app), before, "after a release taken by Help");
        mouse(
            &mut app,
            &layout,
            MouseEventKind::Up(MouseButton::Left),
            14,
            y,
        );

        // Help open over the panel ends the drag by itself.
        grab(&mut app, &layout);
        key(&mut app, &layout, KeyCode::F(1), KeyModifiers::NONE);
        app.folder_tick(Duration::ZERO);
        assert!(!app.folder.as_ref().unwrap().dragging);
        key(&mut app, &layout, KeyCode::Esc, KeyModifiers::NONE);

        // An ordinary drag still resizes and ends at its release.
        let (layout, _) = frame(&mut app, 80, 24);
        grab(&mut app, &layout);
        mouse(&mut app, &layout, drag, 14, y);
        assert_eq!(width(&app), Some(14));
        mouse(
            &mut app,
            &layout,
            MouseEventKind::Up(MouseButton::Left),
            14,
            y,
        );
        assert!(!app.folder.as_ref().unwrap().dragging);
    }

    /// Scrolling is not a way to cancel a name: the wheel over the tree,
    /// or a terminal resize that takes rows away, keeps the field in view
    /// (and with it the keyboard focus and the typed name).
    #[test]
    fn scrolling_and_resizing_keep_a_name_being_typed() {
        let root = fixture();
        for index in 0..40 {
            fs::write(root.path().join(format!("f{index:02}.txt")), "x").unwrap();
        }
        let typed = |app: &AppState| {
            assert_eq!(app.focus, Some(Control::FolderName));
            draft(app).map(|(_, text, _)| text)
        };
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 12);
        app.focus = Some(Control::FolderTree);
        app.input(Input::Command(Command::NewFolderFile), &layout);
        let (layout, _) = frame(&mut app, 80, 12);
        type_text(&mut app, &layout, "typed-name.txt");
        let tree = layout.folder.unwrap().tree;
        for _ in 0..3 {
            mouse(
                &mut app,
                &layout,
                MouseEventKind::ScrollDown,
                tree.x + 2,
                tree.y + 1,
            );
        }
        let _ = frame(&mut app, 80, 12);
        app.folder_tick(Duration::ZERO);
        assert_eq!(typed(&app).as_deref(), Some("typed-name.txt"), "wheel");
        key(&mut app, &layout, KeyCode::Esc, KeyModifiers::NONE);

        // A field low in a tall window, then a much shorter window: the
        // layout built for the new size still has the old scroll position.
        let (layout, _) = frame(&mut app, 80, 30);
        select_entry(&mut app, "f20.txt");
        app.input(Input::Command(Command::RenameFolderEntry), &layout);
        let (layout, _) = frame(&mut app, 80, 30);
        assert!(layout.contains(Control::FolderName));
        type_text(&mut app, &layout, "x");
        let (layout, _) = frame(&mut app, 80, 10);
        app.folder_tick(Duration::ZERO);
        assert_eq!(typed(&app).as_deref(), Some("x.txt"), "resize");
        assert!(!layout.contains(Control::FolderName), "a stale layout");
        let (layout, _) = frame(&mut app, 80, 10);
        assert!(layout.contains(Control::FolderName), "back in view");
        // The wheel stops where the field would leave the view.
        let tree = layout.folder.unwrap().tree;
        for _ in 0..20 {
            mouse(
                &mut app,
                &layout,
                MouseEventKind::ScrollUp,
                tree.x + 2,
                tree.y + 1,
            );
        }
        let (layout, _) = frame(&mut app, 80, 10);
        app.folder_tick(Duration::ZERO);
        assert!(layout.contains(Control::FolderName));
        assert_eq!(typed(&app).as_deref(), Some("x.txt"));
    }

    /// Paste `text` into the focused field; the editor has not answered yet.
    fn paste(app: &mut AppState, layout: &LayoutSnapshot, text: &str) -> u64 {
        let mut spool = crate::spool::Spool::temporary();
        spool.append(text.as_bytes()).unwrap();
        let intent = app.input(Input::Paste(std::sync::Arc::new(spool)), layout);
        let Some(Intent::Editor(Action::FieldPaste(_, generation))) = intent else {
            panic!("no field paste: {intent:?}");
        };
        generation
    }

    /// Rename with the shown name left exactly as it was renames nothing,
    /// by Enter or by a click elsewhere, even when the name has leading or
    /// trailing spaces that an edited name would lose to trimming.
    #[test]
    fn unchanged_name_with_surrounding_spaces_renames_nothing() {
        let root = tempfile::tempdir().unwrap();
        for name in ["notes ", " lead.txt", "other.txt"] {
            fs::write(root.path().join(name), "x").unwrap();
        }
        let mut app = folder_app(root.path(), None);
        for name in ["notes ", " lead.txt"] {
            for click in [false, true] {
                select_entry(&mut app, name);
                let (layout, _) = frame(&mut app, 80, 24);
                app.input(Input::Command(Command::RenameFolderEntry), &layout);
                let (_, text, _) = draft(&app).expect("the name field is open");
                assert_eq!(text, name);
                let (layout, _) = frame(&mut app, 80, 24);
                let intent = if click {
                    let other = app
                        .folder
                        .as_ref()
                        .unwrap()
                        .tree
                        .index_of(Path::new("other.txt"))
                        .unwrap();
                    press(&mut app, &layout, 4, row_y(&layout, other))
                } else {
                    key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE)
                };
                assert!(
                    !matches!(intent, Some(Intent::Editor(Action::FolderEntry(_)))),
                    "{name:?} (click {click}) sent {intent:?}"
                );
                assert!(draft(&app).is_none(), "the field closes");
                assert!(root.path().join(name).exists(), "{name:?} kept its name");
            }
        }
        // An edit is still trimmed.
        select_entry(&mut app, "notes ");
        let (layout, _) = frame(&mut app, 80, 24);
        app.input(Input::Command(Command::RenameFolderEntry), &layout);
        let (layout, _) = frame(&mut app, 80, 24);
        key(&mut app, &layout, KeyCode::End, KeyModifiers::NONE);
        type_text(&mut app, &layout, "x ");
        let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        assert!(
            matches!(&intent, Some(Intent::Editor(Action::FolderEntry(request)))
                if matches!(&request.kind, EntryKind::Rename { name, .. } if name == "notes x")),
            "{intent:?}"
        );
    }

    /// A name that is not UTF-8 shows each invalid sequence as U+FFFD,
    /// three bytes of text where Latin-1 had one byte on disk. The field's
    /// text is not held to a byte limit: Enter on the unchanged name
    /// renames nothing, and an edit keeps the original bytes and sends a
    /// name the file system can judge, here 105 bytes shown as 305.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_lossy_name_longer_as_text_than_on_disk_renames() {
        use std::{
            ffi::OsString,
            os::unix::ffi::{OsStrExt, OsStringExt},
        };
        let root = fixture();
        let mut bytes = vec![0xE9; 100];
        bytes.extend_from_slice(b".txt");
        let original = OsString::from_vec(bytes.clone());
        fs::write(root.path().join(&original), "x").unwrap();
        let mut app = folder_app(root.path(), None);
        let select = |app: &mut AppState| {
            let panel = app.folder.as_mut().unwrap();
            let index = panel.tree.index_of(Path::new(&original)).expect("shown");
            panel.select(index);
            app.focus = Some(Control::FolderTree);
        };
        select(&mut app);
        let (layout, _) = frame(&mut app, 80, 24);
        app.input(Input::Command(Command::RenameFolderEntry), &layout);
        let shown = format!("{}.txt", "\u{FFFD}".repeat(100));
        assert_eq!(shown.len(), 304);
        let (_, text, _) = draft(&app).expect("the name field is open");
        assert_eq!(text, shown);
        // Enter on the unchanged name closes the field and sends nothing.
        let (layout, _) = frame(&mut app, 80, 24);
        assert!(key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE).is_none());
        assert!(draft(&app).is_none(), "{:?}", draft(&app));
        assert!(root.path().join(&original).exists());
        // An edit is sent with the original bytes kept.
        select(&mut app);
        app.input(Input::Command(Command::RenameFolderEntry), &layout);
        let (layout, _) = frame(&mut app, 80, 24);
        key(&mut app, &layout, KeyCode::End, KeyModifiers::NONE);
        type_text(&mut app, &layout, "x");
        let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(draft(&app).and_then(|(_, _, error)| error), None);
        let mut expected = bytes;
        expected.push(b'x');
        let Some(Intent::Editor(Action::FolderEntry(request))) = &intent else {
            panic!("the rename was not sent: {intent:?}");
        };
        assert!(
            matches!(&request.kind, EntryKind::Rename { name, .. } if name.as_bytes() == expected),
            "{request:?}"
        );
        let renamed = answer(&mut app, intent).unwrap();
        assert_eq!(renamed.file_name().unwrap().as_bytes(), expected);
        assert!(!root.path().join(&original).exists());
    }

    /// A name that is not UTF-8, edited so that it trims back to the text
    /// shown, keeps its bytes: it renames nothing and the field closes.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_lossy_name_trimmed_back_to_its_shown_text_renames_nothing() {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};
        let root = fixture();
        let original = OsString::from_vec(b"\xe9.txt".to_vec());
        fs::write(root.path().join(&original), "x").unwrap();
        let mut app = folder_app(root.path(), None);
        let panel = app.folder.as_mut().unwrap();
        let index = panel.tree.index_of(Path::new(&original)).expect("shown");
        panel.select(index);
        app.focus = Some(Control::FolderTree);
        let (layout, _) = frame(&mut app, 80, 24);
        app.input(Input::Command(Command::RenameFolderEntry), &layout);
        let (layout, _) = frame(&mut app, 80, 24);
        key(&mut app, &layout, KeyCode::End, KeyModifiers::NONE);
        type_text(&mut app, &layout, "  ");
        let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        assert!(
            !matches!(intent, Some(Intent::Editor(Action::FolderEntry(_)))),
            "sent {intent:?}"
        );
        assert!(draft(&app).is_none(), "the field closes");
        assert!(root.path().join(&original).exists());
    }

    /// The pasted text comes back from the editor a moment after the paste.
    /// Keys and Enter typed in between wait for it, as in the other fields:
    /// they follow the pasted text, and Enter then renames with all of it
    /// instead of seeing an unchanged name and closing the field. A paste
    /// still on its way when the field closes does not land in the next one.
    #[test]
    fn keys_and_enter_behind_a_paste_wait_for_the_pasted_name() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        select_entry(&mut app, "b.txt");
        let (layout, _) = frame(&mut app, 80, 24);
        app.input(Input::Command(Command::RenameFolderEntry), &layout);
        let (layout, _) = frame(&mut app, 80, 24);
        let generation = paste(&mut app, &layout, "pasted");
        type_text(&mut app, &layout, "-x");
        assert!(key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE).is_none());
        let text = |app: &AppState| draft(app).map(|(_, text, _)| text);
        assert_eq!(text(&app).as_deref(), Some("b.txt"), "still waiting");
        app.event(crate::editor::Event::FieldPaste(
            generation,
            Ok("pasted".into()),
        ));
        assert_eq!(text(&app).as_deref(), Some("pasted-x.txt"));
        let sent = app.tick(Duration::ZERO, &layout);
        let Some(Intent::Editor(Action::FolderEntry(request))) = sent else {
            panic!("the rename was not sent: {sent:?}");
        };
        assert!(
            matches!(&request.kind, EntryKind::Rename { name, .. } if name == "pasted-x.txt"),
            "{request:?}"
        );
        app.event(crate::editor::Event::FolderEntry(
            request.id,
            Err("refused".into()),
        ));

        // Escape closes the field with a paste on its way; the next field
        // does not receive it.
        key(&mut app, &layout, KeyCode::Esc, KeyModifiers::NONE);
        assert!(draft(&app).is_none());
        app.input(Input::Command(Command::RenameFolderEntry), &layout);
        let (layout, _) = frame(&mut app, 80, 24);
        let generation = paste(&mut app, &layout, "late");
        key(&mut app, &layout, KeyCode::Esc, KeyModifiers::NONE);
        app.input(Input::Command(Command::NewFolderFile), &layout);
        let (layout, _) = frame(&mut app, 80, 24);
        app.event(crate::editor::Event::FieldPaste(
            generation,
            Ok("late".into()),
        ));
        assert_eq!(text(&app).as_deref(), Some(""));
        assert!(app.tick(Duration::ZERO, &layout).is_none());
    }

    /// A width saved in a wide terminal is shown capped in a narrower one.
    /// Widening there changes nothing on screen and must not replace the
    /// saved width with the capped one; narrowing does choose a new width.
    #[test]
    fn widening_at_the_cap_keeps_the_saved_width() {
        let root = fixture();
        let saved = FolderPanel {
            width: 60,
            ..FolderPanel::default()
        };
        let mut app = folder_app(root.path(), Some(saved));
        let (layout, _) = frame(&mut app, 80, 24);
        app.focus = Some(Control::FolderTree);
        assert_eq!(app.folder.as_ref().unwrap().effective_width(80), Some(38));
        key(&mut app, &layout, KeyCode::Right, KeyModifiers::ALT);
        assert_eq!(app.folder.as_ref().unwrap().width, 60);
        assert!(app.folder_flush().is_none(), "nothing to save");
        key(&mut app, &layout, KeyCode::Left, KeyModifiers::ALT);
        assert_eq!(app.folder.as_ref().unwrap().width, 36);
    }

    /// P1. A press in the panel never reaches the document; the editor
    /// gets a hit only inside the reduced rectangle.
    #[test]
    fn pointer_presses_in_the_panel_never_move_the_caret() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 24);
        for x in [0, 5, 19] {
            assert!(press(&mut app, &layout, x, 12).is_none());
        }
        assert_eq!(layout.hit(22, 10), Some(Control::Content));
        assert_eq!(layout.hit(21, 10), None, "the gutter");
        assert_eq!(layout.hit(20, 10), Some(Control::FolderDivider));
    }

    /// P2. Order, hidden-file toggling through Folder Options, and the
    /// action buttons option.
    #[test]
    fn tree_order_and_folder_options() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        assert_eq!(labels(&app), ["docs", "src", ".env", "b.txt", "README.md"]);
        let (layout, _) = frame(&mut app, 80, 24);
        app.focus = Some(Control::FolderTree);
        assert!(app.command(Command::FolderOptions, &layout).is_none());
        assert!(matches!(app.modal, Some(Modal::FolderOptions)));
        let (layout, buffer) = frame(&mut app, 80, 24);
        let overlay = layout.overlay.unwrap();
        assert!(
            line(&buffer, overlay.y + 1, 80).contains(">[x] Show hidden files")
                || line(&buffer, overlay.y + 1, 80).contains("[x] Show hidden files")
        );
        // Space toggles the focused checkbox; changes apply immediately.
        app.input(Input::Text(" ".into()), &layout);
        assert_eq!(labels(&app), ["docs", "src", "b.txt", "README.md"]);
        key(&mut app, &layout, KeyCode::Down, KeyModifiers::NONE);
        key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        assert!(!app.folder.as_ref().unwrap().show_buttons);
        let (layout, buffer) = frame(&mut app, 80, 24);
        assert!(line(&buffer, overlay.y + 2, 80).contains("[ ] Show action buttons"));
        // Escape closes and returns focus to the panel.
        key(&mut app, &layout, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.modal.is_none());
        assert_eq!(app.focus, Some(Control::FolderTree));
        let (layout, buffer) = frame(&mut app, 80, 24);
        assert!(layout.target_area(Control::FolderAction(0)).is_none());
        assert!(line(&buffer, 3, 80).starts_with("> docs"));
        // An outside click closes Folder Options too.
        app.command(Command::FolderOptions, &layout);
        let (layout, _) = frame(&mut app, 80, 24);
        press(&mut app, &layout, 0, 1);
        assert!(app.modal.is_none());
    }

    /// F11. A second click completes a double-click only on the same entry:
    /// when the tree changes between the clicks and another entry takes the
    /// clicked row, the click selects it without opening it.
    #[test]
    fn a_changed_row_does_not_complete_a_double_click() {
        let root = fixture();
        fs::write(root.path().join("docs/child.txt"), "x").unwrap();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 24);
        assert_eq!(labels(&app)[0..2], ["docs", "src"]);
        let y = row_y(&layout, 1);
        assert!(press(&mut app, &layout, 4, y).is_none());
        assert_eq!(selected(&app), "src");
        // Expanding `docs` moves `child.txt` into the clicked row.
        app.folder
            .as_mut()
            .unwrap()
            .set_expanded(Path::new("docs"), true);
        frame(&mut app, 80, 24);
        settle(&mut app);
        let (layout, _) = frame(&mut app, 80, 24);
        assert_eq!(labels(&app)[1], "  child.txt");
        assert_eq!(row_y(&layout, 1), y);
        assert!(
            press(&mut app, &layout, 4, y).is_none(),
            "opened on one click"
        );
        assert_eq!(selected(&app), "child.txt");
        // A real double-click on it still opens it.
        let intent = press(&mut app, &layout, 4, y);
        assert!(
            matches!(&intent, Some(Intent::Editor(Action::Open(path))) if *path == root.path().join("docs/child.txt")),
            "{intent:?}"
        );
    }

    /// The first press of a double-click closes the name field, and the rows
    /// move. The second one is for the same entry, unless a key or the wheel came
    /// between them: then it is for what is under the pointer.
    #[test]
    fn the_second_press_after_a_name_is_for_the_same_entry() {
        let root = tempfile::tempdir().unwrap();
        for at in 0..30 {
            fs::write(root.path().join(format!("f{at:02}")), "x").unwrap();
        }
        let opened = |intent: Option<Intent>| match intent {
            Some(Intent::Editor(Action::Open(path))) => {
                Some(path.file_name().unwrap().to_str().unwrap().to_owned())
            }
            _ => None,
        };
        for (between, expected) in [
            ("nothing", (Some("f02"), "f02")),
            ("a key", (None, "f03")),
            ("the wheel", (None, "f06")),
        ] {
            let mut app = folder_app(root.path(), None);
            select_entry(&mut app, "f00");
            let (layout, _) = frame(&mut app, 80, 12);
            app.input(Input::Command(Command::NewFolderFile), &layout);
            let (layout, _) = frame(&mut app, 80, 12);
            let y = row_y(&layout, 3);
            assert!(press(&mut app, &layout, 4, y).is_none());
            assert_eq!(selected(&app), "f02");
            let (layout, _) = frame(&mut app, 80, 12);
            match between {
                "a key" => drop(key(&mut app, &layout, KeyCode::Down, KeyModifiers::NONE)),
                "the wheel" => drop(mouse(&mut app, &layout, MouseEventKind::ScrollDown, 4, y)),
                _ => {}
            }
            let (layout, _) = frame(&mut app, 80, 12);
            let second = opened(press(&mut app, &layout, 4, y));
            let (opens, selects) = expected;
            assert_eq!(second.as_deref(), opens, "{between}");
            assert_eq!(selected(&app), selects, "{between}");
        }

        // The tree is at its end, and the field below the press: the rows above
        // it move down.
        fs::create_dir(root.path().join("z")).unwrap();
        for at in 0..30 {
            fs::create_dir(root.path().join(format!("d{at:02}"))).unwrap();
            fs::remove_file(root.path().join(format!("f{at:02}"))).unwrap();
        }
        let mut app = folder_app(root.path(), None);
        select_entry(&mut app, "z");
        let (layout, _) = frame(&mut app, 80, 12);
        app.input(Input::Command(Command::NewFolderFile), &layout);
        settle(&mut app);
        let _ = frame(&mut app, 80, 12);
        app.folder.as_mut().unwrap().scroll(true, 40);
        let (layout, _) = frame(&mut app, 80, 12);
        let y = row_y(&layout, 27);
        let is_open = |app: &AppState| {
            let row = &app.folder.as_ref().unwrap().tree.rows()[27];
            assert_eq!(row.label(), "d27");
            matches!(row.kind, RowKind::Entry { expanded, .. } if expanded)
        };
        let x = layout.folder.unwrap().tree.x + 4;
        assert!(press(&mut app, &layout, x, y).is_none());
        let (layout, _) = frame(&mut app, 80, 12);
        assert_ne!(row_y(&layout, 27), y);
        assert!(!is_open(&app));
        press(&mut app, &layout, x, y);
        assert!(is_open(&app));
    }

    /// A press that the terminal left out is known only when the button is up
    /// again. It completes a double-click all the same.
    #[test]
    fn a_missed_press_completes_a_double_click() {
        use crate::input::{CLICK_INTERVAL, Input};
        let root = fixture();
        for (input, opens) in [
            (Input::Pointer as fn(MouseEvent) -> Input, false),
            (|press| Input::MissedPress(press, Instant::now()), true),
        ] {
            let mut app = folder_app(root.path(), None);
            let (layout, _) = frame(&mut app, 80, 24);
            let y = row_y(&layout, 3);
            assert!(press(&mut app, &layout, 4, y).is_none());
            let click = app.folder.as_mut().unwrap().click.as_mut().unwrap();
            click.at -= CLICK_INTERVAL + std::time::Duration::from_millis(1);
            let down = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 4,
                row: y,
                modifiers: KeyModifiers::NONE,
            };
            let intent = app.input(input(down), &layout);
            assert_eq!(intent.is_some(), opens, "{intent:?}");
        }
    }

    /// The panel stays on the screen beside a dialog. A click on it closes the
    /// dialog, and a quick second one is on the entry there.
    #[test]
    fn a_double_click_beside_a_dialog_reaches_the_panel() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 24);
        let y = row_y(&layout, 1);
        app.modal = Some(Modal::GoTo(String::new()));
        let (layout, _) = frame(&mut app, 80, 24);
        assert!(press(&mut app, &layout, 4, y).is_none());
        assert!(app.modal.is_none());
        assert_ne!(selected(&app), "src");
        let (layout, _) = frame(&mut app, 80, 24);
        assert!(press(&mut app, &layout, 4, y).is_none());
        assert_eq!(selected(&app), "src");
    }

    /// A click on a row chooses what the buttons above the rows are for. The
    /// second click of a double-click presses none of them, also when it is a
    /// cell off.
    #[test]
    fn a_double_click_on_a_row_presses_no_button() {
        use crate::app::clicks::tests::spared_buttons;
        let root = fixture();
        let start = || folder_app(root.path(), None);
        let mut spared = Vec::new();
        for (width, height) in [(60, 10), (120, 10)] {
            let area = Rect::new(0, 0, width, height);
            let none = |_: &mut AppState, intent: Option<Intent>| assert!(intent.is_none());
            spared.extend(spared_buttons(area, start, none));
        }
        for button in (0..4).map(Control::FolderAction) {
            let pair = (Control::FolderRow(0), button);
            assert!(spared.contains(&pair), "{button:?}");
        }
    }

    /// A menu can cover buttons of the panel. A click beside the menu closes it,
    /// and a quick second one that is a cell off is not on what it covered.
    #[test]
    fn a_double_click_beside_a_menu_spares_the_panel_under_it() {
        use crate::app::{clicks::tests::near, tab_menu::tests::right_click};
        let root = fixture();
        let mut buttons = 0;
        for actions in [true, false] {
            let start = || {
                let mut app = folder_app(root.path(), None);
                let (layout, _) = frame(&mut app, 80, 24);
                if actions {
                    app.command(Command::Menu, &layout);
                } else {
                    let tab = layout.target_area(Control::Tab(TabId(1))).unwrap();
                    right_click(&mut app, Rect::new(0, 0, 80, 24), tab.x + 1, tab.y);
                }
                app
            };
            let menu = frame(&mut start(), 80, 24).0.overlay.unwrap();
            let covers = |cell: (u16, u16)| menu.contains(cell.into());
            for first in (1..22).flat_map(|y| (1..22).map(move |x| (x, y))) {
                for second in near(first).filter(|cell| !covers(first) && covers(*cell)) {
                    let mut app = start();
                    let (layout, _) = frame(&mut app, 80, 24);
                    assert!(press(&mut app, &layout, first.0, first.1).is_none());
                    assert!(app.modal.is_none());
                    let (layout, _) = frame(&mut app, 80, 24);
                    let there = layout.hit(second.0, second.1);
                    buttons += usize::from(matches!(
                        there,
                        Some(Control::FolderAction(_) | Control::FolderOptions)
                    ));
                    let taken = app.pointer_press;
                    assert!(press(&mut app, &layout, second.0, second.1).is_none());
                    assert_eq!(app.pointer_press, taken, "{first:?} {second:?} {there:?}");
                }
            }
        }
        assert!(buttons > 0);
    }

    /// The divider can lie under a dialog's **Close**, or beside it. The second
    /// click of a double-click there does not take hold of it.
    #[test]
    fn a_double_click_on_close_leaves_the_divider() {
        let root = fixture();
        let mut under = 0;
        for width in 24..=38 {
            let saved = FolderPanel {
                width,
                ..FolderPanel::default()
            };
            let mut app = folder_app(root.path(), Some(saved));
            let (layout, _) = frame(&mut app, 80, 24);
            let divider = layout.folder.unwrap().divider.unwrap();
            assert!(app.command(Command::Help, &layout).is_none());
            let (layout, _) = frame(&mut app, 80, 24);
            let close = layout.target_area(Control::HelpClose).unwrap();
            let x = divider.x.clamp(close.x, close.right() - 1);
            if x.abs_diff(divider.x) > 1 {
                continue;
            }
            press(&mut app, &layout, x, close.y);
            let (layout, _) = frame(&mut app, 80, 24);
            let there = layout.hit(divider.x, close.y);
            assert_eq!(there, Some(Control::FolderDivider));
            let down = MouseEventKind::Down(MouseButton::Left);
            let dragging = |app: &mut AppState| {
                mouse(app, &layout, down, divider.x, close.y);
                app.folder.as_ref().unwrap().dragging
            };
            assert!(!dragging(&mut app), "{width}");
            app.forget_click();
            assert!(dragging(&mut app), "{width}");
            under += 1;
        }
        assert!(under > 2);
    }

    /// A drag leaves the divider in another cell, where the next one can take
    /// hold of it at once.
    #[test]
    fn the_divider_can_be_dragged_on_at_once() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        for _ in 0..3 {
            let (layout, _) = frame(&mut app, 80, 24);
            let divider = layout.folder.unwrap().divider.unwrap();
            let left = MouseButton::Left;
            for (kind, x) in [
                (MouseEventKind::Down(left), divider.x),
                (MouseEventKind::Drag(left), divider.x + 1),
                (MouseEventKind::Up(left), divider.x + 1),
            ] {
                mouse(&mut app, &layout, kind, x, divider.y);
            }
            let width = app.folder.as_ref().unwrap().effective_width(80);
            assert_eq!(width, Some(divider.x + 1));
        }
    }

    /// F17. A row deeper than the panel is wide keeps its indicator and a
    /// clipped label: indentation stops short of the last cells.
    #[test]
    fn deep_rows_keep_an_indicator_and_a_label() {
        let root = tempfile::tempdir().unwrap();
        let deep = root.path().join("a/b/c/d/e/f");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("secret.txt"), "x").unwrap();
        let mut app = folder_app(root.path(), None);
        let mut folder = PathBuf::new();
        for name in ["a", "b", "c", "d", "e", "f"] {
            folder.push(name);
            app.folder.as_mut().unwrap().set_expanded(&folder, true);
            frame(&mut app, 80, 24);
            settle(&mut app);
        }
        assert_eq!(labels(&app)[6], "            secret.txt");
        frame(&mut app, 40, 8);
        app.folder.as_mut().unwrap().select(6);
        let (layout, buffer) = frame(&mut app, 40, 8);
        let tree = layout.folder.unwrap().tree;
        assert_eq!(tree.width, 12);
        let shown = line(&buffer, row_y(&layout, 6), tree.width);
        assert!(shown.trim_end().ends_with("- s…"), "{shown:?}");
        let shown = line(&buffer, row_y(&layout, 5), tree.width);
        assert!(shown.trim_end().ends_with("v f"), "{shown:?}");
        // The indicator of the deepest folder is still where a click on it
        // toggles the folder.
        let indicator = shown.find('v').unwrap() as u16;
        press(&mut app, &layout, tree.x + indicator, row_y(&layout, 5));
        assert_eq!(labels(&app).len(), 6);
    }

    /// P3. Select, toggle by indicator and by double-click, open by
    /// double-click, wheel and divider drag.
    #[test]
    fn mouse_selects_toggles_opens_scrolls_and_resizes() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 24);
        // Single click on a row selects it and focuses the panel.
        assert!(press(&mut app, &layout, 4, row_y(&layout, 3)).is_none());
        assert_eq!(selected(&app), "b.txt");
        assert_eq!(app.focus, Some(Control::FolderTree));
        // A click on a folder's indicator toggles it.
        press(&mut app, &layout, 0, row_y(&layout, 1));
        settle(&mut app);
        assert_eq!(labels(&app)[1..4], ["src", "  lib", "  main.rs"]);
        let (layout, buffer) = frame(&mut app, 80, 24);
        assert_eq!(line(&buffer, row_y(&layout, 1), 8), "v src   ");
        // A double-click on a folder's name toggles it.
        let y = row_y(&layout, 1);
        press(&mut app, &layout, 4, y);
        press(&mut app, &layout, 4, y);
        assert_eq!(labels(&app)[1..3], ["src", ".env"]);
        // A double-click on a file opens it (or switches to its open tab).
        let (layout, _) = frame(&mut app, 80, 24);
        let y = row_y(&layout, 4);
        assert!(press(&mut app, &layout, 4, y).is_none());
        let intent = press(&mut app, &layout, 4, y);
        assert!(
            matches!(&intent, Some(Intent::Editor(Action::Open(path))) if *path == root.path().join("README.md")),
            "{intent:?}"
        );
        // Two presses on different rows are not a double-click.
        press(&mut app, &layout, 4, row_y(&layout, 3));
        assert!(press(&mut app, &layout, 4, row_y(&layout, 4)).is_none());
        // The wheel scrolls the tree, not the document.
        let panel = app.folder.as_mut().unwrap();
        for index in 0..40 {
            panel.tree.apply(
                PathBuf::new(),
                Ok((0..40)
                    .map(|n| tree::Entry {
                        name: format!("f{n:02}").into(),
                        kind: Kind::File,
                        link: None,
                    })
                    .collect()),
            );
            let _ = index;
        }
        panel.reselect();
        let (layout, _) = frame(&mut app, 80, 24);
        assert!(mouse(&mut app, &layout, MouseEventKind::ScrollDown, 3, 10).is_none());
        assert_eq!(app.folder.as_ref().unwrap().top, WHEEL_ROWS);
        let (layout, buffer) = frame(&mut app, 80, 24);
        assert!(line(&buffer, layout.folder.unwrap().tree.y, 8).starts_with("- f03"));
        // Dragging the divider resizes within the limits, without a caret
        // move or a text selection.
        let mut intents = Vec::new();
        intents.push(mouse(
            &mut app,
            &layout,
            MouseEventKind::Down(MouseButton::Left),
            20,
            10,
        ));
        intents.push(mouse(
            &mut app,
            &layout,
            MouseEventKind::Drag(MouseButton::Left),
            30,
            10,
        ));
        assert_eq!(app.folder.as_ref().unwrap().width, 30);
        intents.push(mouse(
            &mut app,
            &layout,
            MouseEventKind::Drag(MouseButton::Left),
            70,
            10,
        ));
        assert_eq!(
            app.folder.as_ref().unwrap().width,
            38,
            "the document keeps half"
        );
        intents.push(mouse(
            &mut app,
            &layout,
            MouseEventKind::Drag(MouseButton::Left),
            2,
            10,
        ));
        assert_eq!(app.folder.as_ref().unwrap().width, MIN_WIDTH);
        intents.push(mouse(
            &mut app,
            &layout,
            MouseEventKind::Up(MouseButton::Left),
            2,
            10,
        ));
        assert!(intents.iter().all(Option::is_none), "{intents:?}");
        assert!(app.capture.is_none());
        assert!(!app.folder.as_ref().unwrap().dragging);
        // Either cell of the divider's tab collapses, and either cell of the
        // strip's tab reopens.
        for offset in [0, 1] {
            let (layout, _) = frame(&mut app, 80, 24);
            let collapse = layout.target_area(Control::FolderCollapse).unwrap();
            press(&mut app, &layout, collapse.x + offset, collapse.y);
            assert!(app.folder.as_ref().unwrap().collapsed, "cell {offset}");
            let (layout, _) = frame(&mut app, 80, 24);
            let expand = layout.folder.unwrap().panel;
            press(&mut app, &layout, offset, expand.y + expand.height / 2);
            assert!(!app.folder.as_ref().unwrap().collapsed, "cell {offset}");
        }
        let (layout, _) = frame(&mut app, 80, 24);
        press(&mut app, &layout, 0, 5);
        assert!(!app.folder.as_ref().unwrap().collapsed);
        let (layout, _) = frame(&mut app, 80, 24);
        let options = layout.target_area(Control::FolderOptions).unwrap();
        press(&mut app, &layout, options.x, options.y);
        assert!(matches!(app.modal, Some(Modal::FolderOptions)));
    }

    /// P3. Presses that start outside the panel end wherever they are
    /// released, and a pending guard keeps the panel from opening files.
    #[test]
    fn panel_respects_outside_drags_guards_and_find() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 24);
        // A document selection drag released over a tree row ends.
        app.capture = Some(super::super::Capture {
            control: Control::Content,
            generation: layout.generation,
            press: 1,
            x: 30,
            y: 10,
            click: false,
        });
        mouse(
            &mut app,
            &layout,
            MouseEventKind::Drag(MouseButton::Left),
            5,
            row_y(&layout, 0),
        );
        mouse(
            &mut app,
            &layout,
            MouseEventKind::Up(MouseButton::Left),
            5,
            row_y(&layout, 0),
        );
        assert!(app.capture.is_none());
        assert!(app.tick(Duration::from_secs(5), &layout).is_none());
        // While a guard is pending, a double-click opens nothing.
        app.guard_request = Some(7);
        let y = row_y(&layout, 4);
        assert!(press(&mut app, &layout, 4, y).is_none());
        assert!(press(&mut app, &layout, 4, y).is_none());
        app.guard_request = None;
        // At 44 columns Find extends over the panel; the wheel there scrolls
        // Find, not the tree.
        app.search.open = true;
        let (layout, _) = frame(&mut app, 44, 20);
        let window = layout.search_bounds().unwrap();
        let folder = layout.folder.unwrap();
        assert!(window.x < folder.panel.right(), "{window:?}");
        let top = app.folder.as_ref().unwrap().top;
        mouse(
            &mut app,
            &layout,
            MouseEventKind::ScrollDown,
            window.x,
            window.y + 1,
        );
        assert_eq!(app.folder.as_ref().unwrap().top, top);
        // A refused save stays pending.
        app.folder.as_mut().unwrap().set_collapsed(true);
        assert!(app.folder_flush().is_some());
        assert!(app.folder_flush().is_none());
        app.folder_retry();
        assert!(app.folder_flush().is_some());
        // F14: so does one that failed after it was dispatched; Quit saves
        // it again. A failure for another session changes nothing here.
        let session = app.folder.as_ref().unwrap().session;
        app.event(crate::editor::Event::FolderPanelUnsaved(
            Id::fresh().unwrap(),
        ));
        assert!(app.folder_flush().is_none());
        app.event(crate::editor::Event::FolderPanelUnsaved(session));
        assert!(matches!(
            app.folder_flush(),
            Some(Action::SaveFolderPanel(id, FolderPanel { collapsed: true, .. })) if id == session
        ));
    }

    /// P4. Every panel key, focus moves, and the commands outside a folder
    /// session.
    #[test]
    fn keyboard_moves_expands_opens_and_returns_focus() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        app.focus = Some(Control::Content);
        let (layout, _) = frame(&mut app, 80, 24);
        assert_eq!(app.key_context(), Context::Editor);
        key(&mut app, &layout, KeyCode::Char('t'), KeyModifiers::CONTROL);
        assert_eq!(app.focus, Some(Control::FolderTree));
        assert_eq!(app.key_context(), Context::Folder);
        // Letters never reach the document.
        assert!(app.input(Input::Text("x".into()), &layout).is_none());
        let step = |app: &mut AppState, code| {
            let (layout, _) = frame(app, 80, 24);
            let intent = key(app, &layout, code, KeyModifiers::NONE);
            settle(app);
            intent
        };
        assert_eq!(selected(&app), "docs");
        step(&mut app, KeyCode::Down);
        assert_eq!(selected(&app), "src");
        step(&mut app, KeyCode::Right);
        assert_eq!(labels(&app)[2], "  lib");
        step(&mut app, KeyCode::Right);
        assert_eq!(selected(&app), "lib");
        step(&mut app, KeyCode::Right);
        step(&mut app, KeyCode::Right);
        assert_eq!(selected(&app), "mod.rs");
        step(&mut app, KeyCode::Left);
        assert_eq!(selected(&app), "lib");
        step(&mut app, KeyCode::Left);
        assert_eq!(labels(&app)[3], "  main.rs", "lib collapsed");
        step(&mut app, KeyCode::Left);
        assert_eq!(selected(&app), "src");
        step(&mut app, KeyCode::Enter);
        assert_eq!(labels(&app)[2], ".env", "Enter toggles a folder");
        step(&mut app, KeyCode::End);
        assert_eq!(selected(&app), "README.md");
        let intent = step(&mut app, KeyCode::Enter);
        assert!(matches!(intent, Some(Intent::Editor(Action::Open(_)))));
        step(&mut app, KeyCode::Home);
        assert_eq!(selected(&app), "docs");
        step(&mut app, KeyCode::PageDown);
        assert_eq!(selected(&app), "README.md");
        step(&mut app, KeyCode::PageUp);
        assert_eq!(selected(&app), "docs");
        // Alt+Right / Alt+Left resize by two columns.
        let (layout, _) = frame(&mut app, 80, 24);
        key(&mut app, &layout, KeyCode::Right, KeyModifiers::ALT);
        assert_eq!(app.folder.as_ref().unwrap().width, 22);
        key(&mut app, &layout, KeyCode::Left, KeyModifiers::ALT);
        key(&mut app, &layout, KeyCode::Left, KeyModifiers::ALT);
        assert_eq!(app.folder.as_ref().unwrap().width, 18);
        // Tab moves among the header buttons, the action row and the tree.
        // At 18 columns **Del** is clipped.
        let mut visited = Vec::new();
        for _ in 0..6 {
            key(&mut app, &layout, KeyCode::Tab, KeyModifiers::NONE);
            visited.push(app.focus.unwrap());
        }
        assert_eq!(
            visited,
            [
                Control::FolderOptions,
                Control::FolderCollapse,
                Control::FolderAction(0),
                Control::FolderAction(1),
                Control::FolderAction(2),
                Control::FolderTree
            ]
        );
        // Global commands still work with the panel focused.
        app.focus = Some(Control::FolderTree);
        assert!(matches!(
            key(&mut app, &layout, KeyCode::Char('q'), KeyModifiers::CONTROL),
            Some(Intent::Editor(Action::Guard(crate::editor::After::Quit)))
        ));
        app.focus = Some(Control::FolderTree);
        // Escape and Ctrl+T return to the document.
        key(&mut app, &layout, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(app.focus, Some(Control::Content));
        key(&mut app, &layout, KeyCode::Char('t'), KeyModifiers::CONTROL);
        key(&mut app, &layout, KeyCode::Char('t'), KeyModifiers::CONTROL);
        assert_eq!(app.focus, Some(Control::Content));
        // Ctrl+B collapses; focusing the panel expands it.
        key(&mut app, &layout, KeyCode::Char('b'), KeyModifiers::CONTROL);
        assert!(app.folder.as_ref().unwrap().collapsed);
        key(&mut app, &layout, KeyCode::Char('t'), KeyModifiers::CONTROL);
        assert!(!app.folder.as_ref().unwrap().collapsed);
        assert_eq!(app.focus, Some(Control::FolderTree));
        // Ctrl+B in the panel collapses it and returns focus.
        key(&mut app, &layout, KeyCode::Char('b'), KeyModifiers::CONTROL);
        assert_eq!(app.focus, Some(Control::Content));
    }

    /// Enter and Space press nothing in a window too small to draw the panel,
    /// where it can still have the focus.
    #[test]
    fn a_panel_that_is_not_drawn_is_not_pressed() {
        let root = fixture();
        for focus in [
            Control::FolderTree,
            Control::FolderOptions,
            Control::FolderCollapse,
            Control::FolderAction(0),
            Control::FolderAction(1),
            Control::FolderAction(2),
            Control::FolderAction(3),
        ] {
            for (width, height) in [(120, 24), (39, 7)] {
                for key in [KeyCode::Enter, KeyCode::Char(' ')] {
                    let mut app = folder_app(root.path(), None);
                    app.focus = Some(focus);
                    let (layout, _) = frame(&mut app, width, height);
                    assert_eq!(app.focus, Some(focus));
                    let input = match key {
                        KeyCode::Enter => Input::Key(KeyEvent::new(key, KeyModifiers::NONE)),
                        _ => Input::Text(" ".into()),
                    };
                    let before = labels(&app);
                    let intent = app.input(input, &layout);
                    let pressed = intent.is_some()
                        || app.modal.is_some()
                        || app.folder_naming()
                        || app.folder.as_ref().unwrap().collapsed
                        || labels(&app) != before;
                    assert_eq!(pressed, !layout.too_small(), "{focus:?}, {key:?}");
                }
            }
        }
    }

    #[test]
    fn folder_commands_are_rebindable_listed_and_refused_outside_folder_sessions() {
        assert!(
            super::super::menu::GROUPS
                .iter()
                .any(|(name, commands)| *name == "Folder"
                    && commands.contains(&Command::ToggleFolderPanel)
                    && commands.contains(&Command::FolderOptions))
        );
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let map = &mut app.settings.applied.map;
        map.set_override(
            Context::Global,
            "toggle_folder_panel",
            vec!["Ctrl+K".parse().unwrap()],
        )
        .unwrap();
        map.revalidate().unwrap();
        let (layout, _) = frame(&mut app, 80, 24);
        key(&mut app, &layout, KeyCode::Char('b'), KeyModifiers::CONTROL);
        assert!(!app.folder.as_ref().unwrap().collapsed);
        key(&mut app, &layout, KeyCode::Char('k'), KeyModifiers::CONTROL);
        assert!(app.folder.as_ref().unwrap().collapsed);

        let mut plain = AppState::new();
        plain.screen.session = Some(SessionRow {
            folder: None,
            panel: None,
            ..row(root.path(), None)
        });
        plain.folder_tick(Duration::ZERO);
        let (layout, _) = frame(&mut plain, 80, 24);
        for command in [
            Command::ToggleFolderPanel,
            Command::FocusFolderPanel,
            Command::FolderOptions,
            Command::WidenFolderPanel,
            Command::NarrowFolderPanel,
        ] {
            plain.status = crate::status::StatusMessage::new(crate::status::Severity::Info, "");
            assert!(plain.command(command, &layout).is_none());
            assert_eq!(plain.status.text(), NOT_FOLDER, "{command:?}");
            assert!(plain.modal.is_none());
        }
    }

    /// P5. The panel starts from the saved state, saves changes debounced,
    /// at session switch and at Quit, and is independent per window.
    #[test]
    fn state_restores_saves_debounced_and_is_per_window() {
        let root = fixture();
        let saved = FolderPanel {
            width: 26,
            collapsed: false,
            show_hidden: false,
            show_buttons: false,
            expanded: vec!["src".into(), "src/lib".into(), "gone".into()],
        };
        let mut app = folder_app(root.path(), Some(saved.clone()));
        assert_eq!(
            labels(&app),
            [
                "docs",
                "src",
                "  lib",
                "    mod.rs",
                "  main.rs",
                "b.txt",
                "README.md"
            ]
        );
        // The vanished folder is dropped, which is itself a change to save.
        let session = app.folder.as_ref().unwrap().session;
        let expected = FolderPanel {
            expanded: vec!["src".into(), "src/lib".into()],
            ..saved.clone()
        };
        let save = app.folder_tick(Duration::from_secs(11));
        assert!(
            matches!(&save, Some(Intent::Editor(Action::SaveFolderPanel(id, state))) if *id == session && *state == expected),
            "{save:?}"
        );
        assert!(
            app.folder_tick(Duration::from_secs(20)).is_none(),
            "saved once"
        );

        // A second window on the same session keeps its own panel.
        let mut other = AppState::new();
        other.screen.session = app.screen.session.clone();
        settle(&mut other);
        let (layout, _) = frame(&mut app, 80, 24);
        app.focus = Some(Control::FolderTree);
        app.command(Command::ToggleFolderPanel, &layout);
        assert!(app.folder.as_ref().unwrap().collapsed);
        assert!(!other.folder.as_ref().unwrap().collapsed);

        // Each change restarts the delay.
        assert!(app.folder_tick(Duration::from_secs(30)).is_none());
        app.command(Command::ToggleFolderPanel, &layout);
        app.command(Command::ToggleFolderPanel, &layout);
        assert!(app.folder_tick(Duration::from_millis(30_500)).is_none());
        assert!(app.folder_tick(Duration::from_millis(31_400)).is_none());
        assert!(app.folder_tick(Duration::from_millis(31_500)).is_some());

        // Quit saves what is pending without waiting.
        app.command(Command::ToggleFolderPanel, &layout);
        assert!(matches!(
            app.folder_flush(),
            Some(Action::SaveFolderPanel(id, FolderPanel { collapsed: false, .. })) if id == session
        ));
        assert!(app.folder_flush().is_none());

        // Leaving the session saves its pending state and builds no panel
        // for an ordinary session.
        app.command(Command::ToggleFolderPanel, &layout);
        app.screen.session = Some(SessionRow {
            folder: None,
            panel: None,
            ..row(root.path(), None)
        });
        let save = app.folder_tick(Duration::from_secs(40));
        assert!(
            matches!(&save, Some(Intent::Editor(Action::SaveFolderPanel(id, FolderPanel { collapsed: true, .. }))) if *id == session),
            "{save:?}"
        );
        assert!(app.folder.is_none());
    }

    #[test]
    fn width_rules_follow_the_terminal() {
        // Default: min(30, columns / 4), at least 12.
        assert_eq!(geometry(80, 0, false), Geometry::Open(20));
        assert_eq!(geometry(200, 0, false), Geometry::Open(30));
        assert_eq!(geometry(40, 0, false), Geometry::Open(12));
        // The document keeps at least half.
        // (Panel, divider and gutter leave the document at least half.)
        assert_eq!(geometry(80, 70, false), Geometry::Open(38));
        assert_eq!(geometry(40, 30, false), Geometry::Open(18));
        assert_eq!(geometry(200, 5, false), Geometry::Open(12));
        // Too narrow for a 20-column document beside the minimum panel.
        assert_eq!(geometry(32, 0, false), Geometry::Hidden);
        assert_eq!(geometry(80, 30, true), Geometry::Collapsed);
        assert_eq!(geometry(22, 30, true), Geometry::Collapsed);
        assert_eq!(geometry(21, 30, true), Geometry::Hidden);
    }

    /// Press and release the right button at a cell.
    fn right_click(
        app: &mut AppState,
        layout: &LayoutSnapshot,
        column: u16,
        row: u16,
    ) -> Option<Intent> {
        let down = mouse(
            app,
            layout,
            MouseEventKind::Down(MouseButton::Right),
            column,
            row,
        );
        let up = mouse(
            app,
            layout,
            MouseEventKind::Up(MouseButton::Right),
            column,
            row,
        );
        down.or(up)
    }

    fn type_text(app: &mut AppState, layout: &LayoutSnapshot, text: &str) {
        for ch in text.chars() {
            key(app, layout, KeyCode::Char(ch), KeyModifiers::NONE);
        }
    }

    /// Do what the editor would for a panel request, on the real disk, and
    /// deliver its answer.
    fn answer(app: &mut AppState, intent: Option<Intent>) -> Result<PathBuf, String> {
        let Some(Intent::Editor(Action::FolderEntry(request))) = intent else {
            panic!("expected a folder entry request, got {intent:?}");
        };
        let result = match request.kind {
            EntryKind::Create {
                folder,
                name,
                directory,
            } => {
                let path = folder.join(name);
                if directory {
                    fs::create_dir(&path)
                } else {
                    fs::File::create_new(&path).map(drop)
                }
                .map(|()| path)
                .map_err(|error| error.to_string())
            }
            EntryKind::Rename { from, name } => {
                let to = from.parent().unwrap().join(name);
                fs::rename(&from, &to)
                    .map(|()| to)
                    .map_err(|error| error.to_string())
            }
        };
        app.event(crate::editor::Event::FolderEntry(
            request.id,
            result.clone(),
        ));
        settle(app);
        // A folder that was already listed is listed again in the background.
        if let Ok(path) = &result {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let deadline = crate::test_support::deadline();
            while selected(app) != name {
                assert!(
                    Instant::now() < deadline,
                    "{name} never appeared: {:?} {:?}",
                    labels(app),
                    app.folder.as_ref().unwrap().selected
                );
                app.folder_tick(Duration::ZERO);
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        result
    }

    fn menu(app: &AppState) -> Menu {
        match &app.modal {
            Some(Modal::FolderMenu(menu)) => menu.clone(),
            other => panic!("no context menu: {other:?}"),
        }
    }

    fn draft(app: &AppState) -> Option<(Draft, String, Option<String>)> {
        let edit = app.folder.as_ref()?.edit.as_ref()?;
        Some((
            edit.draft.clone(),
            edit.field.text.clone(),
            edit.error.clone(),
        ))
    }

    /// C1. Right-click opens the menu at the pointer for a row or, below the
    /// tree, for the root; it is fitted on screen. A press and release on
    /// different targets, the header, and the document do nothing.
    /// Shift+F10 opens it below the selected row.
    #[test]
    fn context_menu_opens_by_right_click_and_shift_f10() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 24);
        let index = app
            .folder
            .as_ref()
            .unwrap()
            .tree
            .index_of(Path::new("b.txt"))
            .unwrap();
        let y = row_y(&layout, index);
        assert!(right_click(&mut app, &layout, 6, y).is_none());
        let opened = menu(&app);
        assert_eq!(opened.target, Some((PathBuf::from("b.txt"), Kind::File)));
        assert_eq!(opened.anchor, (6, y));
        assert!(opened.enabled(2) && opened.enabled(3));
        assert_eq!(selected(&app), "b.txt");
        let (layout, buffer) = frame(&mut app, 80, 24);
        let overlay = layout.overlay.unwrap();
        assert_eq!((overlay.x, overlay.y), (6, y));
        let item = layout.target_area(Control::FolderMenuItem(0)).unwrap();
        assert_eq!(buffer[(item.x + 1, item.y)].fg, Color::Green);
        assert!(
            buffer[(item.x + 1, item.y)]
                .modifier
                .contains(Modifier::REVERSED)
        );
        let rename = layout.target_area(Control::FolderMenuItem(2)).unwrap();
        assert_eq!(
            buffer[(rename.x + 1, rename.y)].fg,
            crate::ui::ACCENT_ORANGE
        );
        let delete = layout.target_area(Control::FolderMenuItem(3)).unwrap();
        assert_eq!(buffer[(delete.x + 1, delete.y)].fg, Color::Red);
        // Shift+F10 opens a menu in the Tabs pane too, but nothing from here.
        key(&mut app, &layout, KeyCode::F(10), KeyModifiers::SHIFT);
        assert_eq!(
            menu(&app).target,
            Some((PathBuf::from("b.txt"), Kind::File))
        );
        assert_eq!(app.focus, Some(Control::FolderMenuItem(0)));
        // Escape closes it with no effect.
        key(&mut app, &layout, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.modal.is_none());
        assert_eq!(app.focus, Some(Control::FolderTree));

        // Empty space below the tree: the root, where Rename is disabled and
        // the keyboard skips it.
        let (layout, _) = frame(&mut app, 80, 24);
        let tree = layout.folder.unwrap().tree;
        right_click(&mut app, &layout, 3, tree.y + 10);
        assert_eq!(menu(&app).target, None);
        let (layout, _) = frame(&mut app, 80, 24);
        key(&mut app, &layout, KeyCode::Down, KeyModifiers::NONE);
        key(&mut app, &layout, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(app.focus, Some(Control::FolderMenuItem(4)), "Refresh");
        key(&mut app, &layout, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(app.focus, Some(Control::FolderMenuItem(0)));
        // An outside click closes it.
        press(&mut app, &layout, 60, 10);
        assert!(app.modal.is_none());

        // Near the bottom-right corner the menu shifts to fit.
        let (layout, _) = frame(&mut app, 80, 24);
        right_click(&mut app, &layout, tree.right() - 1, tree.bottom() - 1);
        let (layout, _) = frame(&mut app, 80, 24);
        let overlay = layout.overlay.unwrap();
        assert!(
            overlay.bottom() <= 24 && overlay.right() <= 80,
            "{overlay:?}"
        );
        key(&mut app, &layout, KeyCode::Esc, KeyModifiers::NONE);

        // The press opens the menu for its own row; a release on another
        // row does not change it. The header and the document open
        // nothing, and the document caret does not move.
        let (layout, _) = frame(&mut app, 80, 24);
        let (third, fourth) = (row_y(&layout, 3), row_y(&layout, 4));
        mouse(
            &mut app,
            &layout,
            MouseEventKind::Down(MouseButton::Right),
            4,
            third,
        );
        let pressed = menu(&app).target;
        mouse(
            &mut app,
            &layout,
            MouseEventKind::Up(MouseButton::Right),
            4,
            fourth,
        );
        assert_eq!(menu(&app).target, pressed);
        assert_eq!(menu(&app).anchor, (4, third));
        let (open, _) = frame(&mut app, 80, 24);
        key(&mut app, &open, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.modal.is_none());
        let header = layout.folder.unwrap().panel.y;
        assert!(right_click(&mut app, &layout, 2, header).is_none());
        assert!(app.modal.is_none());
        app.focus = Some(Control::Content);
        assert!(right_click(&mut app, &layout, 50, 10).is_none());
        assert!(app.modal.is_none());
        assert_eq!(app.focus, Some(Control::Content));

        // Shift+F10 in the panel: below the selected row.
        app.focus = Some(Control::FolderTree);
        let index = app.folder.as_ref().unwrap().cursor;
        key(&mut app, &layout, KeyCode::F(10), KeyModifiers::SHIFT);
        let opened = menu(&app);
        assert_eq!(opened.anchor.1, row_y(&layout, index) + 1);
    }

    /// C2. New File and New Folder create inside a selected folder
    /// (expanding it), next to a selected file, and in the root from empty
    /// space, by menu, buttons and commands. A new file opens in a focused
    /// tab; a new folder is selected and expanded.
    #[test]
    fn new_entries_go_where_the_selection_says() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 24);
        // Folder selected, +File button: inside it, and it expands.
        app.folder.as_mut().unwrap().select(1);
        app.focus = Some(Control::FolderAction(0));
        key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        settle(&mut app);
        let (draft_place, ..) = draft(&app).unwrap();
        assert_eq!(
            draft_place,
            Draft::New {
                folder: "src".into(),
                kind: Kind::File
            }
        );
        assert_eq!(app.focus, Some(Control::FolderName));
        assert_eq!(
            labels(&app)[1..3],
            ["src", "  "],
            "the field is the first child"
        );
        let (layout, buffer) = frame(&mut app, 80, 24);
        let field = layout.target_area(Control::FolderName).unwrap();
        assert_eq!(field.y, row_y(&layout, 2));
        assert_eq!(buffer[(field.x - 2, field.y)].symbol(), "-");
        type_text(&mut app, &layout, "x.rs");
        let (layout, buffer) = frame(&mut app, 80, 24);
        assert_eq!(line(&buffer, field.y, 12).trim_end(), "  - x.rs");
        let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(answer(&mut app, intent), Ok(root.path().join("src/x.rs")));
        assert!(draft(&app).is_none());
        assert_eq!(selected(&app), "x.rs");
        assert_eq!(
            app.focus,
            Some(Control::Content),
            "the new file's tab has focus"
        );

        // File selected, menu New Folder: next to it; selected and expanded.
        let (layout, _) = frame(&mut app, 80, 24);
        let index = app
            .folder
            .as_ref()
            .unwrap()
            .tree
            .index_of(Path::new("README.md"))
            .unwrap();
        right_click(&mut app, &layout, 4, row_y(&layout, index));
        let (layout, _) = frame(&mut app, 80, 24);
        press(
            &mut app,
            &layout,
            layout.target_area(Control::FolderMenuItem(1)).unwrap().x + 1,
            layout.target_area(Control::FolderMenuItem(1)).unwrap().y,
        );
        assert_eq!(
            draft(&app).unwrap().0,
            Draft::New {
                folder: PathBuf::new(),
                kind: Kind::Folder
            }
        );
        let (layout, _) = frame(&mut app, 80, 24);
        type_text(&mut app, &layout, "notes");
        let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(answer(&mut app, intent), Ok(root.path().join("notes")));
        assert!(root.path().join("notes").is_dir());
        assert_eq!(selected(&app), "notes");
        assert!(
            app.folder
                .as_ref()
                .unwrap()
                .tree
                .expanded()
                .contains(&PathBuf::from("notes"))
        );
        assert_eq!(app.focus, Some(Control::FolderTree));

        // Empty space: the root. Command New File from the Actions menu.
        let (layout, _) = frame(&mut app, 80, 24);
        let tree = layout.folder.unwrap().tree;
        right_click(&mut app, &layout, 3, tree.y + 15);
        let (layout, _) = frame(&mut app, 80, 24);
        key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            draft(&app).unwrap().0,
            Draft::New {
                folder: PathBuf::new(),
                kind: Kind::File
            }
        );
        key(&mut app, &layout, KeyCode::Esc, KeyModifiers::NONE);
        app.focus = Some(Control::Content);
        app.input(Input::Command(Command::NewFolderDirectory), &layout);
        assert!(matches!(
            draft(&app).unwrap().0,
            Draft::New {
                kind: Kind::Folder,
                ..
            }
        ));
        assert_eq!(app.focus, Some(Control::FolderName));
    }

    /// C3, C5. Name rules show under the field and keep it open; Escape, a
    /// click elsewhere with an invalid name, and focus leaving cancel with
    /// nothing on disk; a click elsewhere with a valid name commits. A
    /// hidden name stays shown while Show hidden files is off.
    #[test]
    fn names_are_checked_inline_and_cancelled_cleanly() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        app.folder.as_mut().unwrap().set_show_hidden(false);
        settle(&mut app);
        let before: Vec<_> = fs::read_dir(root.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        let (layout, _) = frame(&mut app, 80, 24);
        app.input(Input::Command(Command::NewFolderFile), &layout);
        assert!(key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE).is_none());
        assert_eq!(draft(&app).unwrap().2.as_deref(), Some("Enter a name."));
        let (layout, buffer) = frame(&mut app, 80, 24);
        let field = layout.target_area(Control::FolderName).unwrap();
        assert_eq!(line(&buffer, field.y + 1, 15).trim(), "Enter a name.");
        assert_eq!(buffer[(field.x, field.y + 1)].fg, Color::Red);
        type_text(&mut app, &layout, "a/b");
        assert!(key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE).is_none());
        assert_eq!(
            draft(&app).unwrap().2.as_deref(),
            Some("Names cannot contain /.")
        );
        // Escape cancels.
        key(&mut app, &layout, KeyCode::Esc, KeyModifiers::NONE);
        assert!(draft(&app).is_none());
        assert_eq!(app.focus, Some(Control::FolderTree));
        // A click elsewhere in the panel with an invalid name cancels.
        app.input(Input::Command(Command::NewFolderFile), &layout);
        let (layout, _) = frame(&mut app, 80, 24);
        type_text(&mut app, &layout, "..");
        let last = app.folder.as_ref().unwrap().tree.rows().len() - 1;
        assert!(press(&mut app, &layout, 4, row_y(&layout, last)).is_none());
        assert!(draft(&app).is_none());
        // A global command such as Quit still runs while naming.
        app.input(Input::Command(Command::NewFolderFile), &layout);
        let (layout, _) = frame(&mut app, 80, 24);
        type_text(&mut app, &layout, "quit.txt");
        assert!(matches!(
            key(&mut app, &layout, KeyCode::Char('q'), KeyModifiers::CONTROL),
            Some(Intent::Editor(Action::Guard(crate::editor::After::Quit)))
        ));
        key(&mut app, &layout, KeyCode::Esc, KeyModifiers::NONE);
        assert!(draft(&app).is_none());
        // Focus leaving the panel cancels.
        app.input(Input::Command(Command::NewFolderFile), &layout);
        let (layout, _) = frame(&mut app, 80, 24);
        type_text(&mut app, &layout, "kept.txt");
        app.focus = Some(Control::Content);
        app.folder_tick(Duration::ZERO);
        assert!(draft(&app).is_none());
        let after: Vec<_> = fs::read_dir(root.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(before, after, "nothing changed on disk");
        // A click elsewhere with a valid (hidden) name commits it, and the
        // hidden entry is shown and selected.
        let file = app
            .folder
            .as_ref()
            .unwrap()
            .tree
            .index_of(Path::new("b.txt"))
            .unwrap();
        app.folder.as_mut().unwrap().select(file);
        app.input(Input::Command(Command::NewFolderFile), &layout);
        let (layout, _) = frame(&mut app, 80, 24);
        type_text(&mut app, &layout, ".hidden");
        let last = app.folder.as_ref().unwrap().tree.rows().len() - 1;
        let intent = press(&mut app, &layout, 4, row_y(&layout, last));
        assert_eq!(answer(&mut app, intent), Ok(root.path().join(".hidden")));
        assert_eq!(selected(&app), ".hidden");
        assert!(
            !labels(&app).contains(&".env".to_string()),
            "other hidden names stay hidden"
        );
        // An error from the file system shows under a still-open field.
        let (layout, _) = frame(&mut app, 80, 24);
        app.focus = Some(Control::FolderTree);
        app.input(Input::Command(Command::NewFolderFile), &layout);
        type_text(&mut app, &layout, "b.txt");
        let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        assert!(answer(&mut app, intent).is_err());
        assert!(draft(&app).unwrap().2.is_some());
        assert_eq!(app.focus, Some(Control::FolderName));
    }

    /// F1 (review): a deferred Shift+F10 is dropped when the user moves on
    /// before the answer arrives, or when the rename fails.
    #[test]
    fn deferred_context_menu_is_dropped_when_superseded_or_failed() {
        let start_rename = |app: &mut AppState| {
            let (layout, _) = frame(app, 80, 24);
            let index = app
                .folder
                .as_ref()
                .unwrap()
                .tree
                .index_of(Path::new("README.md"))
                .unwrap();
            press(app, &layout, 4, row_y(&layout, index));
            key(app, &layout, KeyCode::Char('r'), KeyModifiers::CONTROL);
            let (layout, _) = frame(app, 80, 24);
            type_text(app, &layout, "NOTES");
            let intent = key(app, &layout, KeyCode::Enter, KeyModifiers::NONE);
            let (layout, _) = frame(app, 80, 24);
            key(app, &layout, KeyCode::F(10), KeyModifiers::SHIFT);
            (intent, layout)
        };

        // Another key after Shift+F10 supersedes it.
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (intent, layout) = start_rename(&mut app);
        key(&mut app, &layout, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(answer(&mut app, intent), Ok(root.path().join("NOTES.md")));
        frame(&mut app, 80, 24);
        assert!(app.modal.is_none(), "{:?}", app.modal);

        // A dialog opened before the answer is not covered, nor reopened later.
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (intent, _) = start_rename(&mut app);
        app.help = true;
        assert_eq!(answer(&mut app, intent), Ok(root.path().join("NOTES.md")));
        frame(&mut app, 80, 24);
        app.help = false;
        frame(&mut app, 80, 24);
        assert!(app.modal.is_none(), "{:?}", app.modal);

        // A failed rename drops it.
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (intent, _) = start_rename(&mut app);
        fs::remove_file(root.path().join("README.md")).unwrap();
        assert!(answer(&mut app, intent).is_err());
        frame(&mut app, 80, 24);
        assert!(app.modal.is_none(), "{:?}", app.modal);
    }

    /// F6: a folder session whose folder is missing saves from the launch
    /// directory.
    #[test]
    fn save_destination_falls_back_when_the_folder_is_missing() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        app.set_launch_directory("/tmp/launch".into());
        let away = root.path().with_extension("away");
        fs::rename(root.path(), &away).unwrap();
        app.open_picker(crate::picker::Mode::Save, Some(TabId(1)), None);
        let directory = match &app.modal {
            Some(Modal::Open(dialog)) => dialog.directory.clone(),
            other => panic!("picker did not open: {other:?}"),
        };
        fs::rename(&away, root.path()).unwrap();
        assert_eq!(directory, Path::new("/tmp/launch"));
    }

    /// F6: in a folder session Save As (including a remote tab's Save) starts
    /// at the folder root; Export keeps the launch directory.
    #[test]
    fn save_destinations_start_at_the_folder_root() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        app.set_launch_directory("/tmp/launch".into());
        for (mode, expected) in [
            (crate::picker::Mode::Save, root.path()),
            (crate::picker::Mode::SaveRemote, root.path()),
            (crate::picker::Mode::Export, Path::new("/tmp/launch")),
        ] {
            app.modal = None;
            app.open_picker(mode, Some(TabId(1)), None);
            let Some(Modal::Open(dialog)) = &app.modal else {
                panic!("{mode:?}: picker did not open");
            };
            assert_eq!(dialog.directory, expected, "{mode:?}");
        }
    }

    /// F1: Shift+F10 pressed while a rename is still being applied is not
    /// lost: the menu opens for the renamed entry once the rename lands.
    #[test]
    fn context_menu_key_during_a_rename_opens_for_the_new_name() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 24);
        let index = app
            .folder
            .as_ref()
            .unwrap()
            .tree
            .index_of(Path::new("README.md"))
            .unwrap();
        press(&mut app, &layout, 4, row_y(&layout, index));
        key(&mut app, &layout, KeyCode::Char('r'), KeyModifiers::CONTROL);
        let (layout, _) = frame(&mut app, 80, 24);
        type_text(&mut app, &layout, "NOTES");
        let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        // The key arrives before the editor answers the rename.
        let (layout, _) = frame(&mut app, 80, 24);
        assert!(key(&mut app, &layout, KeyCode::F(10), KeyModifiers::SHIFT).is_none());
        assert_eq!(answer(&mut app, intent), Ok(root.path().join("NOTES.md")));
        // The runtime lays out the renamed tree before the next input.
        frame(&mut app, 80, 24);
        let Some(Modal::FolderMenu(menu)) = &app.modal else {
            panic!("menu did not open: {:?}", app.modal);
        };
        assert_eq!(
            menu.target.as_ref().map(|(path, _)| path.as_path()),
            Some(Path::new("NOTES.md"))
        );
    }

    /// C3, C4 (panel side). Rename starts with the stem selected, renames
    /// in place, keeps a renamed folder expanded with its children, and
    /// leaves an unchanged name alone.
    /// Every editing key stays in the name field: none reaches the tree
    /// (where Delete would delete the entry and Enter open it).
    #[test]
    fn editing_keys_stay_in_the_name_field() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        frame(&mut app, 80, 24);
        let index = app
            .folder
            .as_ref()
            .unwrap()
            .tree
            .index_of(Path::new("README.md"))
            .unwrap();
        app.folder.as_mut().unwrap().select(index);
        app.focus = Some(Control::FolderTree);
        let (layout, _) = frame(&mut app, 80, 24);
        key(&mut app, &layout, KeyCode::Char('r'), KeyModifiers::CONTROL);
        let text = |app: &AppState| draft(app).map(|(_, text, _)| text);
        for (code, modifiers, expected) in [
            (KeyCode::End, KeyModifiers::NONE, "README.md"),
            (KeyCode::Backspace, KeyModifiers::NONE, "README.m"),
            (KeyCode::Home, KeyModifiers::NONE, "README.m"),
            (KeyCode::Delete, KeyModifiers::NONE, "EADME.m"),
            (KeyCode::End, KeyModifiers::NONE, "EADME.m"),
            (KeyCode::Left, KeyModifiers::NONE, "EADME.m"),
            (KeyCode::Backspace, KeyModifiers::NONE, "EADMEm"),
            (KeyCode::Char('_'), KeyModifiers::SHIFT, "EADME_m"),
        ] {
            let (layout, _) = frame(&mut app, 80, 24);
            let intent = key(&mut app, &layout, code, modifiers);
            assert!(intent.is_none(), "{code:?}: {intent:?}");
            assert!(app.modal.is_none(), "{code:?} opened {:?}", app.modal);
            assert_eq!(app.focus, Some(Control::FolderName), "{code:?}");
            assert_eq!(text(&app).as_deref(), Some(expected), "{code:?}");
        }
    }

    /// The Ren button renames the row selected by a click.
    #[test]
    fn the_ren_button_renames_the_clicked_row() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 24);
        let index = app
            .folder
            .as_ref()
            .unwrap()
            .tree
            .index_of(Path::new("b.txt"))
            .unwrap();
        press(&mut app, &layout, 4, row_y(&layout, index));
        let (layout, _) = frame(&mut app, 80, 24);
        let ren = layout.target_area(Control::FolderAction(2)).unwrap();
        press(&mut app, &layout, ren.x, ren.y);
        assert_eq!(
            draft(&app).map(|(draft, _, _)| draft),
            Some(Draft::Rename("b.txt".into()))
        );
        assert_eq!(app.focus, Some(Control::FolderName));
        let (layout, _) = frame(&mut app, 80, 24);
        type_text(&mut app, &layout, "c");
        let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(answer(&mut app, intent), Ok(root.path().join("c.txt")));
    }

    /// A right-press that sends a pending name only sends it: no menu opens
    /// then or on the release, and once the answer lands a second
    /// right-click opens the menu.
    #[test]
    fn a_right_press_that_sends_a_name_opens_no_menu() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        frame(&mut app, 80, 24);
        let index = app
            .folder
            .as_ref()
            .unwrap()
            .tree
            .index_of(Path::new("b.txt"))
            .unwrap();
        app.folder.as_mut().unwrap().select(index);
        app.focus = Some(Control::FolderTree);
        let (layout, _) = frame(&mut app, 80, 24);
        key(&mut app, &layout, KeyCode::Char('r'), KeyModifiers::CONTROL);
        type_text(&mut app, &layout, "c");
        let (layout, _) = frame(&mut app, 80, 24);
        let y = row_y(&layout, 0);
        let intent = mouse(
            &mut app,
            &layout,
            MouseEventKind::Down(MouseButton::Right),
            6,
            y,
        );
        assert!(app.modal.is_none(), "{:?}", app.modal);
        mouse(
            &mut app,
            &layout,
            MouseEventKind::Up(MouseButton::Right),
            6,
            y,
        );
        assert!(app.modal.is_none(), "{:?}", app.modal);
        assert!(answer(&mut app, intent).is_ok());
        let (layout, _) = frame(&mut app, 80, 24);
        right_click(&mut app, &layout, 6, row_y(&layout, 0));
        assert!(matches!(app.modal, Some(Modal::FolderMenu(_))));
    }

    /// The context menu opens on the right button's press, as native menus
    /// do; a terminal that never reports the release (or reports it after
    /// pointer motion elsewhere) still gets the menu, and the release that
    /// follows the press leaves it open.
    #[test]
    fn the_context_menu_opens_on_the_right_press() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 24);
        let index = app
            .folder
            .as_ref()
            .unwrap()
            .tree
            .index_of(Path::new("b.txt"))
            .unwrap();
        let y = row_y(&layout, index);
        mouse(
            &mut app,
            &layout,
            MouseEventKind::Down(MouseButton::Right),
            6,
            y,
        );
        assert_eq!(
            menu(&app).target,
            Some((PathBuf::from("b.txt"), Kind::File))
        );
        let (layout, _) = frame(&mut app, 80, 24);
        mouse(
            &mut app,
            &layout,
            MouseEventKind::Up(MouseButton::Right),
            6,
            y,
        );
        assert!(matches!(app.modal, Some(Modal::FolderMenu(_))));
        assert_eq!(app.focus, Some(Control::FolderMenuItem(0)));
    }

    /// The menu stays whole and inside a window that becomes smaller while it
    /// is open, wherever in the panel it was opened.
    #[test]
    fn the_context_menu_stays_inside_a_smaller_window() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let tree = frame(&mut app, 80, 24).0.folder.unwrap().tree;
        assert!(tree.height > 10);
        for y in tree.y..tree.bottom() {
            let mut app = folder_app(root.path(), None);
            let (layout, _) = frame(&mut app, 80, 24);
            right_click(&mut app, &layout, 6, y);
            assert!(matches!(app.modal, Some(Modal::FolderMenu(_))), "{y}");
            for (width, height) in [(80, 24), (72, 13), (40, 8), (120, 40)] {
                let (layout, _) = frame(&mut app, width, height);
                let menu = layout.overlay.unwrap();
                assert_eq!(menu.intersection(layout.area), menu, "{y} {width}x{height}");
                for item in 0..5 {
                    let item = Control::FolderMenuItem(item);
                    assert!(layout.contains(item), "{y} {width}x{height} {item:?}");
                }
            }
        }
    }

    /// The selected row is reverse video while the panel has focus, and
    /// white on a fixed dark grey (not dim reverse video) while it does not.
    #[test]
    fn an_unfocused_selection_stays_readable() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        frame(&mut app, 80, 24);
        let index = app
            .folder
            .as_ref()
            .unwrap()
            .tree
            .index_of(Path::new("src"))
            .unwrap();
        app.folder.as_mut().unwrap().select(index);
        app.focus = Some(Control::FolderTree);
        let (layout, buffer) = frame(&mut app, 80, 24);
        let y = row_y(&layout, index);
        let name = &buffer[(layout.folder.unwrap().tree.x + 2, y)];
        assert!(name.modifier.contains(Modifier::REVERSED));
        app.focus = Some(Control::Content);
        let (_, buffer) = frame(&mut app, 80, 24);
        let tree = layout.folder.unwrap().tree;
        for x in [tree.x, tree.x + 2, tree.right() - 1] {
            let cell = &buffer[(x, y)];
            assert_eq!(
                (cell.fg, cell.bg),
                (Color::Indexed(231), Color::Indexed(240)),
                "{x}"
            );
            assert!(!cell.modifier.contains(Modifier::DIM), "{x}");
            assert!(!cell.modifier.contains(Modifier::REVERSED), "{x}");
        }
    }

    /// A rename started from the context menu with the mouse edits the
    /// field: Backspace deletes, the row shows only the field's text (no
    /// leftover characters from the old name), and Enter renames rather
    /// than opening the file.
    #[test]
    fn a_rename_from_the_menu_edits_and_commits_the_field() {
        let root = fixture();
        fs::write(root.path().join("abcdef.txt"), "body").unwrap();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 24);
        let index = app
            .folder
            .as_ref()
            .unwrap()
            .tree
            .index_of(Path::new("abcdef.txt"))
            .unwrap();
        let y = row_y(&layout, index);
        right_click(&mut app, &layout, 6, y);
        let (layout, _) = frame(&mut app, 80, 24);
        let rename = layout.target_area(Control::FolderMenuItem(2)).unwrap();
        assert!(press(&mut app, &layout, rename.x + 1, rename.y).is_none());
        assert_eq!(app.focus, Some(Control::FolderName));
        let (layout, _) = frame(&mut app, 80, 24);
        // The stem is selected: Backspace removes it, then one more
        // Backspace does nothing at the start.
        key(&mut app, &layout, KeyCode::Backspace, KeyModifiers::NONE);
        let (layout, buffer) = frame(&mut app, 80, 24);
        let field = layout.target_area(Control::FolderName).unwrap();
        let shown = (field.x..field.x + field.width)
            .map(|x| buffer[(x, field.y)].symbol())
            .collect::<String>();
        assert_eq!(shown.trim_end(), ".txt", "{shown:?}");
        type_text(&mut app, &layout, "a_b");
        let (layout, buffer) = frame(&mut app, 80, 24);
        let shown = (field.x..field.x + field.width)
            .map(|x| buffer[(x, field.y)].symbol())
            .collect::<String>();
        assert_eq!(shown.trim_end(), "a_b.txt", "{shown:?}");
        // The text is not underlined, so the underscore stays visible; the
        // empty rest of the field is.
        assert!(
            !buffer[(field.x + 1, field.y)]
                .modifier
                .contains(Modifier::UNDERLINED)
        );
        assert!(
            buffer[(field.x + 8, field.y)]
                .modifier
                .contains(Modifier::UNDERLINED)
        );
        let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(answer(&mut app, intent), Ok(root.path().join("a_b.txt")));
    }

    #[test]
    fn rename_edits_in_place_and_follows_the_entry() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 24);
        let index = app
            .folder
            .as_ref()
            .unwrap()
            .tree
            .index_of(Path::new("README.md"))
            .unwrap();
        press(&mut app, &layout, 4, row_y(&layout, index));
        let before = LayoutSnapshot::signature(&app);
        key(&mut app, &layout, KeyCode::Char('r'), KeyModifiers::CONTROL);
        // The runtime rebuilds the layout only when the signature changes;
        // the field's target must appear even though no row changed.
        assert_ne!(LayoutSnapshot::signature(&app), before);
        let edit = app.folder.as_ref().unwrap().edit.clone().unwrap();
        assert_eq!(edit.draft, Draft::Rename("README.md".into()));
        assert_eq!(edit.field.selection(), 0..6);
        let (layout, buffer) = frame(&mut app, 80, 24);
        let field = layout.target_area(Control::FolderName).unwrap();
        assert!(
            buffer[(field.x, field.y)]
                .modifier
                .contains(Modifier::REVERSED)
        );
        type_text(&mut app, &layout, "NOTES");
        let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(answer(&mut app, intent), Ok(root.path().join("NOTES.md")));
        assert_eq!(selected(&app), "NOTES.md");
        assert!(!labels(&app).contains(&"README.md".to_string()));

        // Unchanged: nothing is sent.
        let (layout, _) = frame(&mut app, 80, 24);
        key(&mut app, &layout, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert!(key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE).is_none());
        assert!(draft(&app).is_none());

        // A folder with its child expanded keeps its state under the new name.
        let panel = app.folder.as_mut().unwrap();
        panel.set_expanded(Path::new("src"), true);
        settle(&mut app);
        let panel = app.folder.as_mut().unwrap();
        panel.set_expanded(Path::new("src/lib"), true);
        settle(&mut app);
        let index = app
            .folder
            .as_ref()
            .unwrap()
            .tree
            .index_of(Path::new("src"))
            .unwrap();
        app.folder.as_mut().unwrap().select(index);
        app.focus = Some(Control::FolderTree);
        let (layout, _) = frame(&mut app, 80, 24);
        key(&mut app, &layout, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert_eq!(
            app.folder
                .as_ref()
                .unwrap()
                .edit
                .as_ref()
                .unwrap()
                .field
                .selection(),
            0..3,
            "a folder's whole name is selected"
        );
        type_text(&mut app, &layout, "code");
        let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(answer(&mut app, intent), Ok(root.path().join("code")));
        let shown = labels(&app);
        assert!(shown.contains(&"code".to_string()), "{shown:?}");
        assert!(shown.contains(&"    mod.rs".to_string()), "{shown:?}");
        let expanded = app.folder.as_ref().unwrap().tree.expanded();
        assert_eq!(expanded, [PathBuf::from("code"), PathBuf::from("code/lib")]);
        assert_eq!(selected(&app), "code");
    }

    /// An unsaved file as the editor reports it to a Delete.
    fn main_rs() -> crate::editor::shared::UnsavedFile {
        crate::editor::shared::UnsavedFile {
            path: "/p/src/main.rs".into(),
            label: "main.rs in src".into(),
        }
    }

    fn delete_dialog(app: &AppState) -> delete::Dialog {
        match &app.modal {
            Some(Modal::FolderDelete(dialog)) => (**dialog).clone(),
            other => panic!("no Delete confirmation: {other:?}"),
        }
    }

    /// Run the panel until the Delete confirmation has its survey.
    fn wait_ready(app: &mut AppState) {
        let deadline = crate::test_support::deadline();
        while !delete_dialog(app).survey.done {
            assert!(Instant::now() < deadline, "survey did not finish");
            app.folder_tick(Duration::ZERO);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn select_entry(app: &mut AppState, path: &str) {
        let panel = app.folder.as_mut().unwrap();
        let index = panel.tree.index_of(Path::new(path)).expect("shown");
        panel.select(index);
        app.focus = Some(Control::FolderTree);
    }

    fn confirmed(request: &DeleteRequest) -> Identity {
        match request.entry {
            Confirmed::Here(identity) => identity,
            ref other => panic!("{other:?}"),
        }
    }

    fn sent_delete(intent: Option<Intent>) -> DeleteRequest {
        match intent {
            Some(Intent::Editor(Action::FolderDelete(request))) => request,
            other => panic!("expected a delete request, got {other:?}"),
        }
    }

    /// Finish a started delete on the real disk and deliver the result.
    fn finish_delete(app: &mut AppState, request: &DeleteRequest) {
        app.event(crate::editor::Event::FolderDelete(
            request.id,
            DeleteReply::Started,
        ));
        assert!(app.modal.is_none());
        assert_eq!(
            app.status.text(),
            format!(
                "Deleting {}…",
                request.path.file_name().unwrap().to_string_lossy()
            )
        );
        if confirmed(request).folder {
            fs::remove_dir_all(&request.path).unwrap();
        } else {
            fs::remove_file(&request.path).unwrap();
        }
        app.event(crate::editor::Event::FolderDelete(
            request.id,
            DeleteReply::Done(Ok(1)),
        ));
        settle(app);
    }

    /// A double-click asks no more than one question, wherever the next one has
    /// its button: Delete can be where the Actions menu's item was, and Delete
    /// Anyway is where Delete was, and there again when more files have unsaved
    /// edits by then. A later click presses it.
    #[test]
    fn a_double_click_on_delete_only_asks() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        settle(&mut app);
        select_entry(&mut app, "src");
        let draw = |app: &mut AppState| frame(app, 80, 16).0;
        let layout = draw(&mut app);
        key(&mut app, &layout, KeyCode::Delete, KeyModifiers::NONE);
        wait_ready(&mut app);
        let confirm = draw(&mut app).target_area(Control::FolderDeleteConfirm);
        let at = confirm.map(|area| (area.x + 1, area.y)).unwrap();
        let layout = draw(&mut app);
        key(&mut app, &layout, KeyCode::Esc, KeyModifiers::NONE);

        let command = |(category, (_, commands)): (_, &(_, &[Command]))| {
            let mut commands = commands.iter();
            let row = commands.position(|command| *command == Command::DeleteFolderEntry)?;
            Some((category, row))
        };
        let mut categories = crate::app::menu::GROUPS.iter().enumerate();
        let (category, row) = categories.find_map(command).unwrap();
        app.modal = Some(Modal::Menu(crate::app::menu::Menu {
            category,
            row,
            commands_focused: true,
        }));
        let layout = draw(&mut app);
        assert_eq!(layout.hit(at.0, at.1), Some(Control::MenuItem(row)));
        let later = crate::input::CLICK_INTERVAL * 2;
        let click = |app: &mut AppState| {
            let layout = draw(app);
            press(app, &layout, at.0, at.1)
        };
        assert!(click(&mut app).is_none());
        wait_ready(&mut app);
        assert!(draw(&mut app).contains(Control::FolderDeleteConfirm));
        assert!(click(&mut app).is_none());
        crate::app::clicks::tests::age_last_click(&mut app, later);
        let request = sent_delete(click(&mut app));
        app.event(crate::editor::Event::FolderDelete(
            request.id,
            DeleteReply::Unsaved(vec![main_rs()]),
        ));
        let there = draw(&mut app).hit(at.0, at.1);
        assert_eq!(there, Some(Control::FolderDeleteAnyway));
        assert!(click(&mut app).is_none());
        crate::app::clicks::tests::age_last_click(&mut app, later);
        let request = sent_delete(click(&mut app));
        assert_eq!(request.confirmed, Some(vec![main_rs().path]));
        // Another window has edited one more file by now.
        let new_rs = crate::editor::shared::UnsavedFile {
            path: "/p/src/new.rs".into(),
            label: "new.rs in src".into(),
        };
        let more = vec![main_rs(), new_rs];
        app.event(crate::editor::Event::FolderDelete(
            request.id,
            DeleteReply::Unsaved(more.clone()),
        ));
        for _ in 0..3 {
            assert!(click(&mut app).is_none());
        }
        crate::app::clicks::tests::age_last_click(&mut app, later);
        let request = sent_delete(click(&mut app));
        let paths = more.into_iter().map(|file| file.path).collect();
        assert_eq!(request.confirmed, Some(paths));
    }

    /// D1. Delete by key, menu and button: the confirmation counts a
    /// folder exactly, focuses Cancel, and Cancel, Escape and an outside
    /// click change nothing. Delete appears only once counting finished.
    #[test]
    fn delete_confirms_with_exact_counts_and_backs_out_cleanly() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        app.folder
            .as_mut()
            .unwrap()
            .set_expanded(Path::new("src"), true);
        settle(&mut app);
        select_entry(&mut app, "src");
        let (layout, _) = frame(&mut app, 120, 24);

        // Delete key; Cancel by Enter on the focused Cancel.
        assert!(key(&mut app, &layout, KeyCode::Delete, KeyModifiers::NONE).is_none());
        assert_eq!(app.focus, Some(Control::FolderDeleteCancel));
        wait_ready(&mut app);
        assert_eq!(
            delete_dialog(&app).text(),
            "Delete folder src and everything in it permanently?\n2 files and 1 subfolder"
        );
        // Both buttons fit the smallest supported terminal.
        let (small, _) = frame(&mut app, 40, 8);
        assert!(small.contains(Control::FolderDeleteConfirm));
        assert!(small.contains(Control::FolderDeleteCancel));
        let (layout, buffer) = frame(&mut app, 120, 24);
        assert!(layout.contains(Control::FolderDeleteConfirm));
        let confirm = layout.target_area(Control::FolderDeleteConfirm).unwrap();
        assert_eq!(buffer[(confirm.x + 1, confirm.y)].fg, Color::Red);
        assert!(key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE).is_none());
        assert!(app.modal.is_none());
        assert_eq!(app.focus, Some(Control::FolderTree));

        // Escape.
        let (layout, _) = frame(&mut app, 120, 24);
        key(&mut app, &layout, KeyCode::Delete, KeyModifiers::NONE);
        wait_ready(&mut app);
        let (layout, _) = frame(&mut app, 120, 24);
        assert!(key(&mut app, &layout, KeyCode::Esc, KeyModifiers::NONE).is_none());
        assert!(app.modal.is_none());

        // The context menu's Delete, dismissed by an outside click.
        let (layout, _) = frame(&mut app, 120, 24);
        let y = row_y(&layout, app.folder.as_ref().unwrap().cursor);
        right_click(&mut app, &layout, 4, y);
        assert!(menu(&app).enabled(3));
        app.focus = Some(Control::FolderMenuItem(3));
        let (layout, _) = frame(&mut app, 120, 24);
        key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        wait_ready(&mut app);
        let (layout, _) = frame(&mut app, 120, 24);
        let overlay = layout.overlay.unwrap();
        assert!(press(&mut app, &layout, overlay.x.saturating_sub(1), overlay.y).is_none());
        assert!(app.modal.is_none());

        // The Del button, then Delete: the request carries the survey.
        app.focus = Some(Control::FolderAction(3));
        let (layout, _) = frame(&mut app, 120, 24);
        key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        wait_ready(&mut app);
        let (layout, _) = frame(&mut app, 120, 24);
        let confirm = layout.target_area(Control::FolderDeleteConfirm).unwrap();
        let request = sent_delete(press(&mut app, &layout, confirm.x + 1, confirm.y));
        assert_eq!(request.path, root.path().join("src"));
        let entry = confirmed(&request);
        assert!(entry.folder && !entry.link);
        assert_eq!(request.confirmed, None);
        // Waiting for the editor: Escape and outside clicks wait too.
        let (layout, _) = frame(&mut app, 120, 24);
        assert!(!layout.contains(Control::FolderDeleteConfirm));
        key(&mut app, &layout, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.modal.is_some());

        // Unsaved edits: the second confirmation; Cancel backs out.
        app.event(crate::editor::Event::FolderDelete(
            request.id,
            DeleteReply::Unsaved(vec![main_rs()]),
        ));
        assert_eq!(app.focus, Some(Control::FolderDeleteCancel));
        assert_eq!(
            delete_dialog(&app).text(),
            "Unsaved edits will be lost in 1 file:\nmain.rs in src"
        );
        let (layout, _) = frame(&mut app, 120, 24);
        assert!(layout.contains(Control::FolderDeleteAnyway));
        key(&mut app, &layout, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.modal.is_none());
        assert!(root.path().join("src/main.rs").exists());

        // Delete Anyway sends the files the user agreed to lose.
        let (layout, _) = frame(&mut app, 120, 24);
        key(&mut app, &layout, KeyCode::Delete, KeyModifiers::NONE);
        wait_ready(&mut app);
        app.focus = Some(Control::FolderDeleteConfirm);
        let (layout, _) = frame(&mut app, 120, 24);
        let request = sent_delete(key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE));
        app.event(crate::editor::Event::FolderDelete(
            request.id,
            DeleteReply::Unsaved(vec![main_rs()]),
        ));
        app.focus = Some(Control::FolderDeleteAnyway);
        let (layout, _) = frame(&mut app, 120, 24);
        let request = sent_delete(key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(request.confirmed, Some(vec![main_rs().path]));

        // A refusal closes the dialog and says why.
        app.event(crate::editor::Event::FolderDelete(
            request.id,
            DeleteReply::Refused("Wait for main.rs to finish saving.".into()),
        ));
        assert!(app.modal.is_none());
        assert_eq!(app.status.text(), "Wait for main.rs to finish saving.");
        assert_eq!(app.status.severity, Severity::Warning);
        assert!(root.path().join("src").exists());
    }

    /// The root cannot be deleted: the menu's Delete is disabled for empty
    /// space and nothing opens without a selected entry.
    #[test]
    fn the_root_cannot_be_deleted() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 120, 24);
        let tree = layout.folder.unwrap().tree;
        right_click(&mut app, &layout, tree.x + 2, tree.bottom() - 1);
        assert!(!menu(&app).enabled(3));
        app.folder_begin_delete(Some(None));
        assert!(!matches!(app.modal, Some(Modal::FolderDelete(_))));
    }

    /// The opened folder listed below a link to its parent (`up/proj` when
    /// `proj/up -> ..`) is the root under another spelling: its menu dims
    /// Rename and Delete, and neither starts from the keyboard. The link
    /// itself and ordinary entries keep both.
    #[test]
    fn the_root_reached_through_a_link_cannot_be_renamed_or_deleted() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("proj");
        fs::create_dir_all(root.join("inner")).unwrap();
        std::os::unix::fs::symlink("..", root.join("up")).unwrap();
        let mut app = folder_app(&root, None);
        app.folder
            .as_mut()
            .unwrap()
            .set_expanded(Path::new("up"), true);
        settle(&mut app);

        select_entry(&mut app, "up/proj");
        let (layout, _) = frame(&mut app, 120, 24);
        app.folder_menu_for_selection(&layout);
        let opened = menu(&app);
        assert_eq!(
            opened.target,
            Some((PathBuf::from("up/proj"), Kind::Folder))
        );
        assert!(opened.enabled(0) && opened.enabled(1) && opened.enabled(4));
        assert!(!opened.enabled(2), "Rename is offered for the root");
        assert!(!opened.enabled(3), "Delete is offered for the root");
        app.modal = None;
        app.folder_begin_rename(None);
        assert!(app.folder.as_ref().unwrap().edit.is_none());
        assert_eq!(app.status.text(), "The folder root cannot be renamed.");
        app.folder_begin_delete(None);
        assert!(!matches!(app.modal, Some(Modal::FolderDelete(_))));
        assert_eq!(app.status.text(), "The folder root cannot be deleted.");

        for entry in ["up", "inner"] {
            select_entry(&mut app, entry);
            let (layout, _) = frame(&mut app, 120, 24);
            app.folder_menu_for_selection(&layout);
            let opened = menu(&app);
            assert!(opened.enabled(2) && opened.enabled(3), "{entry}");
            app.modal = None;
        }
    }

    /// Entries reached through a link to a folder outside the opened folder
    /// can be changed, but Delete names their real path and New and Rename
    /// warn with it. The link itself, and entries inside the folder, get no
    /// warning.
    #[test]
    fn changes_outside_the_folder_name_the_real_path() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("proj");
        let outside = fixture.path().join("elsewhere");
        fs::create_dir_all(root.join("inner")).unwrap();
        fs::create_dir_all(outside.join("docs")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("ext")).unwrap();
        let real = fs::canonicalize(&outside).unwrap();
        let mut app = folder_app(&root, None);
        app.folder
            .as_mut()
            .unwrap()
            .set_expanded(Path::new("ext"), true);
        settle(&mut app);

        select_entry(&mut app, "ext/docs");
        app.folder_begin_delete(None);
        wait_ready(&mut app);
        assert_eq!(
            delete_dialog(&app).text(),
            format!(
                "Delete folder docs and everything in it permanently?\n\
                 It is outside proj, at {}\n0 files and 0 subfolders",
                real.join("docs").display()
            )
        );
        app.modal = None;

        select_entry(&mut app, "ext/docs");
        app.folder_begin_rename(None);
        let renaming = format!("Renaming outside proj: {}", real.join("docs").display());
        assert_eq!(app.status.text(), renaming);
        // The editor's next screen carries the tab's own message; the
        // warning stays while the name is edited, also before a notice.
        // Then the notice shows, and the tab's message after that.
        let mut screen = app.screen.clone();
        screen.message = "Ready".into();
        app.update(screen.clone(), false);
        assert_eq!(app.status.text(), renaming);
        app.message("b.txt — Saved");
        assert_eq!(app.status.text(), renaming);
        app.folder.as_mut().unwrap().edit = None;
        app.update(screen, false);
        assert_eq!(app.status.text(), "b.txt — Saved");
        app.end_notice();
        assert_eq!(app.status.text(), "Ready");
        app.folder_begin_new(None, false);
        assert_eq!(
            app.status.text(),
            format!("Creating outside proj: {}", real.join("docs").display())
        );
        app.folder.as_mut().unwrap().edit = None;

        // The link itself, and an entry inside the folder: no warning.
        for entry in ["ext", "inner"] {
            select_entry(&mut app, entry);
            app.folder_begin_delete(None);
            wait_ready(&mut app);
            assert!(delete_dialog(&app).outside.is_none(), "{entry}");
            app.modal = None;
            app.folder_begin_rename(None);
            assert_eq!(app.status.text(), app.screen.message, "{entry}");
            app.folder.as_mut().unwrap().edit = None;
        }
    }

    /// The warning of a name edit outside the folder goes with the edit. What
    /// the window had to say meanwhile was not lost with a letter of the name:
    /// it shows after the edit.
    #[test]
    fn the_outside_warning_ends_with_the_edit() {
        const FAILED: &str = "Export did not publish: disk full";
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("proj");
        let outside = fixture.path().join("elsewhere");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(outside.join("docs")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("ext")).unwrap();
        for (export, rename) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut app = folder_app(&root, None);
            app.folder
                .as_mut()
                .unwrap()
                .set_expanded(Path::new("ext"), true);
            settle(&mut app);
            let message = app.screen.message.clone();
            select_entry(&mut app, "ext/docs");
            app.folder_begin_rename(None);
            let warning = app.status.clone();
            assert!(warning.text().starts_with("Renaming outside proj: "));
            let (layout, _) = frame(&mut app, 80, 24);
            if export {
                app.message("b.txt — Saved");
                app.event(crate::editor::Event::Exported(FAILED.into()));
                app.present_export_feedback();
                app.status_drawn();
            }
            type_text(&mut app, &layout, "docs2");
            assert_eq!(app.status, warning);
            if rename {
                let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
                answer(&mut app, intent).unwrap();
                fs::rename(outside.join("docs2"), outside.join("docs")).unwrap();
            } else {
                key(&mut app, &layout, KeyCode::Esc, KeyModifiers::NONE);
            }
            assert!(app.folder.as_ref().unwrap().edit.is_none());
            if export {
                assert_eq!(app.status.text(), "b.txt — Saved");
                app.present_export_feedback();
                assert_eq!(app.status.text(), FAILED);
            } else {
                assert_eq!(app.status.text(), message);
            }
        }
    }

    /// F01: a link in the entry's path that changes while the name field is
    /// open does not let Rename or New act somewhere the warning did not
    /// name. Enter shows the new location and acts only on the next Enter,
    /// bound to that location.
    #[test]
    fn a_link_changed_during_naming_is_reviewed_before_acting() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("project");
        let inside = root.join("inside");
        let outside = fixture.path().join("outside");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(inside.join("notes.txt"), "inside").unwrap();
        fs::write(outside.join("notes.txt"), "outside").unwrap();
        std::os::unix::fs::symlink("inside", root.join("alias")).unwrap();
        let real = fs::canonicalize(&outside).unwrap();
        let mut app = folder_app(&root, None);
        app.folder
            .as_mut()
            .unwrap()
            .set_expanded(Path::new("alias"), true);
        settle(&mut app);
        let retarget = || {
            fs::remove_file(root.join("alias")).unwrap();
            std::os::unix::fs::symlink("../outside", root.join("alias")).unwrap();
        };

        select_entry(&mut app, "alias/notes.txt");
        app.folder_begin_rename(None);
        let message = app.screen.message.clone();
        assert_eq!(app.status.text(), message, "inside the folder: no warning");
        retarget();
        let (layout, _) = frame(&mut app, 80, 24);
        type_text(&mut app, &layout, "renamed");
        assert!(key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE).is_none());
        let warning = format!(
            "Renaming outside project: {}",
            real.join("notes.txt").display()
        );
        assert_eq!(app.status.text(), warning);
        let (_, _, error) = draft(&app).unwrap();
        assert!(
            error
                .as_deref()
                .is_some_and(|error| error.contains(&real.join("notes.txt").display().to_string())),
            "{error:?}"
        );
        assert!(inside.join("notes.txt").exists() && outside.join("notes.txt").exists());
        // The second Enter acts there, bound to that location.
        let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        let Some(Intent::Editor(Action::FolderEntry(request))) = &intent else {
            panic!("{intent:?}");
        };
        assert_eq!(request.location.as_deref(), Some(real.as_path()));
        answer(&mut app, intent).unwrap();
        assert!(outside.join("renamed.txt").exists());

        // New File the same way: the field opened for `alias` inside.
        fs::remove_file(root.join("alias")).unwrap();
        std::os::unix::fs::symlink("inside", root.join("alias")).unwrap();
        select_entry(&mut app, "alias");
        app.folder_begin_new(None, false);
        assert_eq!(app.status.text(), message);
        retarget();
        let (layout, _) = frame(&mut app, 80, 24);
        type_text(&mut app, &layout, "extra.txt");
        assert!(key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE).is_none());
        assert_eq!(
            app.status.text(),
            format!("Creating outside project: {}", real.display())
        );
        assert!(!outside.join("extra.txt").exists() && !inside.join("extra.txt").exists());
    }

    /// F9: while a delete runs, New File, New Folder and another Delete are
    /// refused with the reason and open nothing; while a rename waits for
    /// its answer, they do nothing at all, so no second request races it.
    #[test]
    fn new_and_delete_wait_for_a_running_delete_or_an_unanswered_request() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        select_entry(&mut app, "src");
        app.folder_begin_delete(None);
        wait_ready(&mut app);
        app.focus = Some(Control::FolderDeleteConfirm);
        let (layout, _) = frame(&mut app, 120, 24);
        let request = sent_delete(key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE));
        app.event(crate::editor::Event::FolderDelete(
            request.id,
            DeleteReply::Started,
        ));
        select_entry(&mut app, "docs");
        for (label, begin) in [
            (
                "New File",
                (|app: &mut AppState| app.folder_begin_new(None, false)) as fn(&mut AppState),
            ),
            ("New Folder", |app| app.folder_begin_new(None, true)),
            ("Delete", |app| app.folder_begin_delete(None)),
        ] {
            app.message("cleared");
            begin(&mut app);
            assert_eq!(app.status.text(), WAIT_FOR_DELETE, "{label}");
            assert!(draft(&app).is_none(), "{label} opened a name field");
            assert!(app.modal.is_none(), "{label} opened a dialog");
        }
        fs::remove_dir_all(root.path().join("src")).unwrap();
        app.event(crate::editor::Event::FolderDelete(
            request.id,
            DeleteReply::Done(Ok(5)),
        ));
        assert!(app.folder.as_ref().unwrap().deleting.is_none());
        settle(&mut app);

        // A rename sent and not yet answered.
        select_entry(&mut app, "b.txt");
        let (layout, _) = frame(&mut app, 80, 24);
        app.input(Input::Command(Command::RenameFolderEntry), &layout);
        let (layout, _) = frame(&mut app, 80, 24);
        type_text(&mut app, &layout, "x");
        let sent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        assert!(matches!(sent, Some(Intent::Editor(Action::FolderEntry(_)))));
        app.message("cleared");
        app.folder_begin_new(None, false);
        app.folder_begin_new(None, true);
        app.folder_begin_delete(None);
        assert_eq!(app.status.text(), "cleared");
        assert!(app.modal.is_none(), "no delete confirmation opened");
        let edit = app
            .folder
            .as_ref()
            .unwrap()
            .edit
            .as_ref()
            .expect("the rename");
        assert!(edit.request.is_some() && matches!(edit.draft, Draft::Rename(_)));
    }

    /// After a delete the rows go and the next sibling, else the previous
    /// one, else the parent is selected. Panel changes wait while a delete
    /// runs.
    #[test]
    fn deleted_rows_go_and_the_selection_moves_to_a_neighbour() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        {
            let panel = app.folder.as_mut().unwrap();
            panel.set_expanded(Path::new("src"), true);
            panel.set_expanded(Path::new("src/lib"), true);
        }
        settle(&mut app);
        assert_eq!(
            labels(&app),
            [
                "docs",
                "src",
                "  lib",
                "    mod.rs",
                "  main.rs",
                ".env",
                "b.txt",
                "README.md"
            ]
        );

        // A folder: the next sibling.
        select_entry(&mut app, "src");
        app.folder_begin_delete(None);
        wait_ready(&mut app);
        app.focus = Some(Control::FolderDeleteConfirm);
        let (layout, _) = frame(&mut app, 120, 24);
        let request = sent_delete(key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE));
        app.event(crate::editor::Event::FolderDelete(
            request.id,
            DeleteReply::Started,
        ));
        let progress = |app: &mut AppState, deleted| {
            let reply = DeleteReply::Progress(deleted);
            app.event(crate::editor::Event::FolderDelete(request.id, reply));
            app.status.text().to_owned()
        };
        assert_eq!(progress(&mut app, 1), "Deleting src… 1 item deleted");
        assert_eq!(progress(&mut app, 3), "Deleting src… 3 items deleted");
        // While it runs, other panel changes wait. Progress leaves the reason,
        // and does not take the row back after the next key either: the editor
        // reports it there.
        app.folder_begin_rename(None);
        assert_eq!(app.status.text(), WAIT_FOR_DELETE);
        assert_eq!(progress(&mut app, 4), WAIT_FOR_DELETE);
        app.end_notice();
        assert_eq!(progress(&mut app, 5), app.screen.message);
        fs::remove_dir_all(root.path().join("src")).unwrap();
        app.event(crate::editor::Event::FolderDelete(
            request.id,
            DeleteReply::Done(Ok(5)),
        ));
        assert_eq!(app.status.text(), "Deleted src.");
        assert_eq!(labels(&app), ["docs", ".env", "b.txt", "README.md"]);
        assert_eq!(selected(&app), ".env");
        assert!(app.folder.as_ref().unwrap().state().expanded.is_empty());

        // The last entry: the previous sibling.
        select_entry(&mut app, "README.md");
        app.folder_begin_delete(None);
        wait_ready(&mut app);
        assert_eq!(delete_dialog(&app).text(), "Delete README.md permanently?");
        app.focus = Some(Control::FolderDeleteConfirm);
        let (layout, _) = frame(&mut app, 120, 24);
        let request = sent_delete(key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE));
        finish_delete(&mut app, &request);
        assert_eq!(labels(&app), ["docs", ".env", "b.txt"]);
        assert_eq!(selected(&app), "b.txt");

        // An only child: the parent.
        fs::write(root.path().join("docs/only.md"), "x").unwrap();
        app.folder
            .as_mut()
            .unwrap()
            .set_expanded(Path::new("docs"), true);
        settle(&mut app);
        select_entry(&mut app, "docs/only.md");
        app.folder_begin_delete(None);
        wait_ready(&mut app);
        app.focus = Some(Control::FolderDeleteConfirm);
        let (layout, _) = frame(&mut app, 120, 24);
        let request = sent_delete(key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE));
        finish_delete(&mut app, &request);
        assert_eq!(selected(&app), "docs");

        // A failure part-way lists what remains and reports it.
        fs::create_dir_all(root.path().join("docs/keep")).unwrap();
        select_entry(&mut app, "docs");
        app.folder_begin_delete(None);
        wait_ready(&mut app);
        app.focus = Some(Control::FolderDeleteConfirm);
        let (layout, _) = frame(&mut app, 120, 24);
        let request = sent_delete(key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE));
        app.event(crate::editor::Event::FolderDelete(
            request.id,
            DeleteReply::Started,
        ));
        let reason = "Could not delete docs/keep: Permission denied. 1 item was deleted.";
        app.event(crate::editor::Event::FolderDelete(
            request.id,
            DeleteReply::Done(Err(reason.into())),
        ));
        assert_eq!(app.status.text(), reason);
        assert_eq!(app.status.severity, Severity::Warning);
        settle(&mut app);
        let deadline = crate::test_support::deadline();
        while !labels(&app).contains(&"  keep".to_owned()) {
            assert!(Instant::now() < deadline, "{:?}", labels(&app));
            app.folder_tick(Duration::ZERO);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The action row uses role colors.
    #[test]
    fn action_buttons_use_role_colors() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, buffer) = frame(&mut app, 120, 24);
        for (index, color) in [
            (0u8, Color::Green),
            (1, Color::Green),
            (2, crate::ui::ACCENT_ORANGE),
            (3, Color::Red),
        ] {
            let rect = layout.target_area(Control::FolderAction(index)).unwrap();
            assert_eq!(buffer[(rect.x + 1, rect.y)].fg, color);
        }
    }

    /// Tick with the clock moved past each poll interval until `done`.
    fn poll_until(app: &mut AppState, clock: &mut Duration, done: impl Fn(&AppState) -> bool) {
        let deadline = crate::test_support::deadline();
        while !done(app) {
            assert!(
                Instant::now() < deadline,
                "never happened: {:?} {:?}",
                labels(app),
                app.status.text()
            );
            *clock += POLL_INTERVAL;
            app.folder_tick(*clock);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Tick a few cycles, giving the lister time to answer, without
    /// expecting anything.
    fn idle_cycles(app: &mut AppState, clock: &mut Duration) {
        for _ in 0..5 {
            *clock += POLL_INTERVAL;
            app.folder_tick(*clock);
            std::thread::sleep(Duration::from_millis(20));
            app.folder_tick(*clock);
        }
    }

    fn has(app: &AppState, label: &str) -> bool {
        labels(app).iter().any(|row| row == label)
    }

    /// L3: outside changes to folders on screen are picked up by polling;
    /// the selection stays on its entry and row, or moves to the nearest
    /// survivor; a vanished expanded folder goes from the tree and the
    /// saved state.
    #[test]
    fn outside_changes_are_followed_and_the_selection_stays() {
        let root = fixture();
        for index in 0..30 {
            fs::write(root.path().join(format!("f{index:02}")), "").unwrap();
        }
        let saved = FolderPanel {
            expanded: vec!["src".into()],
            ..FolderPanel::default()
        };
        let mut app = folder_app(root.path(), Some(saved));
        let mut clock = Duration::ZERO;
        let _ = frame(&mut app, 80, 14);
        // `src` is on screen now, and still checked after scrolling away.
        app.folder_tick(clock);
        select_entry(&mut app, "f20");
        let _ = frame(&mut app, 80, 14);
        let panel = app.folder.as_ref().unwrap();
        let (cursor, offset) = (panel.cursor, panel.cursor - panel.top);
        assert!(panel.top > 0, "the tree is scrolled");

        fs::write(root.path().join("a.txt"), "").unwrap();
        fs::create_dir(root.path().join("src/new")).unwrap();
        fs::remove_file(root.path().join("f03")).unwrap();
        poll_until(&mut app, &mut clock, |app| {
            has(app, "a.txt") && has(app, "  new") && !has(app, "f03")
        });
        let panel = app.folder.as_ref().unwrap();
        assert_eq!(selected(&app), "f20");
        assert_eq!(panel.cursor, cursor + 1, "one row more above");
        assert_eq!(panel.cursor - panel.top, offset, "same place on screen");

        // The selected entry vanishes: the nearest survivor is selected.
        fs::remove_file(root.path().join("f20")).unwrap();
        poll_until(&mut app, &mut clock, |app| !has(app, "f20"));
        assert_eq!(selected(&app), "f21");

        // An expanded folder that vanished leaves the tree and saved state.
        fs::remove_dir_all(root.path().join("src")).unwrap();
        poll_until(&mut app, &mut clock, |app| !has(app, "src"));
        assert!(!labels(&app).iter().any(|row| row.contains("main.rs")));
        assert!(app.folder.as_ref().unwrap().state().expanded.is_empty());
        assert_eq!(
            app.folder_tick(clock + SAVE_DELAY + POLL_INTERVAL)
                .map(|_| ())
                .or_else(|| app.folder_flush().map(|_| ())),
            Some(()),
            "the change is saved"
        );
    }

    /// The tree was scrolled with the wheel so the selection is off screen:
    /// an outside change must not snap the view back to the selection. The
    /// view stays on the rows it showed, also when a row appears above them.
    #[test]
    fn an_outside_change_keeps_a_wheel_scrolled_view() {
        let root = fixture();
        for index in 0..60 {
            fs::write(root.path().join(format!("f{index:02}")), "").unwrap();
        }
        let mut app = folder_app(root.path(), None);
        let mut clock = Duration::ZERO;
        let (layout, _) = frame(&mut app, 80, 14);
        app.folder_tick(clock);
        let tree = layout.folder.unwrap().tree;
        for _ in 0..10 {
            mouse(
                &mut app,
                &layout,
                MouseEventKind::ScrollDown,
                tree.x + 2,
                tree.y + 2,
            );
        }
        let _ = frame(&mut app, 80, 14);
        let panel = app.folder.as_ref().unwrap();
        let top = panel.top;
        let first = panel.tree.rows()[top].label();
        assert_eq!(
            (panel.cursor, top),
            (0, 30),
            "scrolled away from the selection"
        );
        fs::write(root.path().join("zzz.txt"), "").unwrap();
        poll_until(&mut app, &mut clock, |app| has(app, "zzz.txt"));
        assert_eq!(app.folder.as_ref().unwrap().top, top, "the view jumped");
        // A row added above the view moves the view down with its rows.
        fs::write(root.path().join("a.txt"), "").unwrap();
        poll_until(&mut app, &mut clock, |app| has(app, "a.txt"));
        let panel = app.folder.as_ref().unwrap();
        assert_eq!(panel.top, top + 1);
        assert_eq!(panel.tree.rows()[panel.top].label(), first);
        assert_eq!(selected(&app), "docs", "the selection is unchanged");
    }

    /// L3: folders off screen for a minute and collapsed folders are not
    /// polled; expanding again and Refresh list them.
    #[test]
    fn hidden_and_collapsed_folders_wait_for_expand_or_refresh() {
        let root = fixture();
        let saved = FolderPanel {
            expanded: vec!["src".into(), "docs".into()],
            ..FolderPanel::default()
        };
        let mut app = folder_app(root.path(), Some(saved));
        let mut clock = Duration::ZERO;
        let (layout, _) = frame(&mut app, 80, 24);
        app.folder_tick(clock);

        // Collapsed: not polled; expanding again lists it again.
        select_entry(&mut app, "docs");
        key(&mut app, &layout, KeyCode::Left, KeyModifiers::NONE);
        fs::write(root.path().join("docs/guide.md"), "").unwrap();
        idle_cycles(&mut app, &mut clock);
        key(&mut app, &layout, KeyCode::Right, KeyModifiers::NONE);
        assert!(has(&app, "docs"), "rows stay while listing again");
        poll_until(&mut app, &mut clock, |app| has(app, "  guide.md"));

        // Hidden for over a minute (panel collapsed): not polled.
        key(&mut app, &layout, KeyCode::Char('b'), KeyModifiers::CONTROL);
        assert!(app.folder.as_ref().unwrap().collapsed);
        clock += SEEN_WINDOW + POLL_INTERVAL;
        app.folder_tick(clock);
        fs::write(root.path().join("src/late.rs"), "").unwrap();
        idle_cycles(&mut app, &mut clock);
        assert!(!has(&app, "  late.rs"));
        // Refresh lists every expanded folder at once.
        let (layout, _) = frame(&mut app, 80, 24);
        app.input(Input::Command(Command::RefreshFolderPanel), &layout);
        let deadline = crate::test_support::deadline();
        while !has(&app, "  late.rs") {
            assert!(Instant::now() < deadline, "{:?}", labels(&app));
            app.folder_tick(clock);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Refresh is offered by the context menu and Folder Options.
    #[test]
    fn refresh_is_in_the_context_menu_and_folder_options() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let clock = Duration::ZERO;
        app.folder_tick(clock);
        let (layout, buffer) = frame(&mut app, 80, 24);
        let _ = buffer;
        app.focus = Some(Control::FolderTree);
        key(&mut app, &layout, KeyCode::F(10), KeyModifiers::SHIFT);
        let (layout, buffer) = frame(&mut app, 80, 24);
        let item = layout.target_area(Control::FolderMenuItem(4)).unwrap();
        assert!(line(&buffer, item.y, 80).contains("Refresh"));
        fs::write(root.path().join("from_menu"), "").unwrap();
        for _ in 0..4 {
            key(&mut app, &layout, KeyCode::Down, KeyModifiers::NONE);
        }
        assert_eq!(app.focus, Some(Control::FolderMenuItem(4)));
        key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        let wait = |app: &mut AppState, name: &str| {
            let deadline = crate::test_support::deadline();
            while !has(app, name) {
                assert!(Instant::now() < deadline, "{:?}", labels(app));
                app.folder_tick(clock);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait(&mut app, "from_menu");

        app.input(Input::Command(Command::FolderOptions), &layout);
        let (layout, buffer) = frame(&mut app, 80, 24);
        let button = layout.target_area(Control::FolderOptionsRefresh).unwrap();
        assert!(line(&buffer, button.y, 80).contains("[Refresh] [Close]"));
        fs::write(root.path().join("from_options"), "").unwrap();
        key(&mut app, &layout, KeyCode::Tab, KeyModifiers::NONE);
        key(&mut app, &layout, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(app.focus, Some(Control::FolderOptionsRefresh));
        key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        wait(&mut app, "from_options");
    }

    /// L3: a poll during an inline name is ordered against it: a listing
    /// that already shows the rename leaves the request to finish; one
    /// that keeps the entry leaves the field alone; one where the entry
    /// or the New folder vanished cancels the field with a message.
    #[test]
    fn polls_and_inline_names_do_not_trip_each_other() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let mut clock = Duration::ZERO;
        let (layout, _) = frame(&mut app, 80, 24);
        select_entry(&mut app, "b.txt");
        key(&mut app, &layout, KeyCode::Char('r'), KeyModifiers::CONTROL);
        type_text(&mut app, &layout, "c");
        let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        let Some(Intent::Editor(Action::FolderEntry(request))) = intent else {
            panic!("expected a rename request: {intent:?}");
        };
        // The editor renamed it; a poll sees the result before the reply.
        fs::rename(root.path().join("b.txt"), root.path().join("c.txt")).unwrap();
        poll_until(&mut app, &mut clock, |app| has(app, "c.txt"));
        let edit = app.folder.as_ref().unwrap().edit.clone().unwrap();
        assert_eq!(edit.request, Some(request.id), "still waiting");
        app.event(crate::editor::Event::FolderEntry(
            request.id,
            Ok(root.path().join("c.txt")),
        ));
        assert!(app.folder.as_ref().unwrap().edit.is_none());
        assert_eq!(selected(&app), "c.txt");
        assert_eq!(app.focus, Some(Control::FolderTree));

        // A listing that keeps the entry leaves an open field alone.
        let (layout, _) = frame(&mut app, 80, 24);
        key(&mut app, &layout, KeyCode::Char('r'), KeyModifiers::CONTROL);
        type_text(&mut app, &layout, "d");
        fs::write(root.path().join("unrelated"), "").unwrap();
        poll_until(&mut app, &mut clock, |app| has(app, "unrelated"));
        let edit = app.folder.as_ref().unwrap().edit.clone().unwrap();
        assert_eq!(edit.field.text, "d.txt");
        assert_eq!(app.focus, Some(Control::FolderName));
        // The entry vanishes: the field closes with a message.
        fs::remove_file(root.path().join("c.txt")).unwrap();
        poll_until(&mut app, &mut clock, |app| !has(app, "c.txt"));
        assert!(app.folder.as_ref().unwrap().edit.is_none());
        assert_eq!(app.status.text(), "c.txt no longer exists.");
        assert_eq!(app.focus, Some(Control::FolderTree));

        // New File inside a folder that vanishes.
        let (layout, _) = frame(&mut app, 80, 24);
        select_entry(&mut app, "docs");
        app.input(Input::Command(Command::NewFolderFile), &layout);
        assert!(draft(&app).is_some());
        fs::remove_dir(root.path().join("docs")).unwrap();
        poll_until(&mut app, &mut clock, |app| !has(app, "docs"));
        assert!(draft(&app).is_none());
        assert_eq!(app.status.text(), "docs no longer exists.");
    }

    /// L4: a root that disappears is reported with Retry; the panel's
    /// other commands wait; the tree returns with its expanded folders by
    /// Retry or by polling.
    #[test]
    fn a_vanished_root_is_reported_and_recovers() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("project");
        let moved = parent.path().join("moved");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/main.rs"), "").unwrap();
        fs::write(root.join("README.md"), "").unwrap();
        let saved = FolderPanel {
            expanded: vec!["src".into()],
            ..FolderPanel::default()
        };
        let mut app = folder_app(&root, Some(saved));
        let mut clock = Duration::ZERO;
        let tree = ["src", "  main.rs", "README.md"].map(String::from).to_vec();
        assert_eq!(labels(&app), tree);
        let _ = frame(&mut app, 80, 24);

        fs::rename(&root, &moved).unwrap();
        poll_until(&mut app, &mut clock, |app| {
            app.folder.as_ref().unwrap().root_message().is_some()
        });
        let (layout, buffer) = frame(&mut app, 80, 24);
        let area = layout.folder.unwrap().tree;
        let message = line(&buffer, area.y, area.width);
        assert!(message.starts_with("Folder not found: "), "{message}");
        assert_eq!(buffer[(area.x, area.y)].fg, Color::Red);
        let retry = layout.target_area(Control::FolderRetry).unwrap();
        assert!(line(&buffer, retry.y, area.width).starts_with("[Retry]"));
        assert!(layout.target_area(Control::FolderRow(0)).is_none());
        // Other panel commands wait; collapse still works.
        app.focus = Some(Control::FolderTree);
        app.input(Input::Command(Command::NewFolderFile), &layout);
        assert!(draft(&app).is_none());
        assert!(app.status.text().starts_with("Folder not found: "));
        assert_eq!(app.status.severity, Severity::Warning);
        key(&mut app, &layout, KeyCode::F(10), KeyModifiers::SHIFT);
        assert!(app.modal.is_none());
        key(&mut app, &layout, KeyCode::Char('b'), KeyModifiers::CONTROL);
        assert!(app.folder.as_ref().unwrap().collapsed);
        key(&mut app, &layout, KeyCode::Char('b'), KeyModifiers::CONTROL);
        // The saved expanded folders are kept while it is missing.
        assert_eq!(
            app.folder.as_ref().unwrap().state().expanded,
            ["src"].map(PathBuf::from)
        );

        // Back, and Retry restores the tree with its expanded folders.
        fs::rename(&moved, &root).unwrap();
        let (layout, _) = frame(&mut app, 80, 24);
        let retry = layout.target_area(Control::FolderRetry).unwrap();
        press(&mut app, &layout, retry.x + 1, retry.y);
        let deadline = crate::test_support::deadline();
        while labels(&app) != tree {
            assert!(Instant::now() < deadline, "{:?}", labels(&app));
            app.folder_tick(clock);
            std::thread::sleep(Duration::from_millis(5));
        }

        // Gone and back again: polling alone recovers.
        fs::rename(&root, &moved).unwrap();
        poll_until(&mut app, &mut clock, |app| {
            app.folder.as_ref().unwrap().root_message().is_some()
        });
        fs::rename(&moved, &root).unwrap();
        poll_until(&mut app, &mut clock, |app| labels(app) == tree);
    }

    /// Enter on each of the panel's own controls does what a click does:
    /// Folder Options opens its window, Retry lists the folder again without
    /// waiting for a poll, the orange tab collapses the panel and returns
    /// focus to the document, and the action buttons start New File, New
    /// Folder, Rename and Delete for the selection.
    #[test]
    fn enter_on_the_panel_controls_acts_like_a_click() {
        fn enter(app: &mut AppState, control: Control) -> Option<Intent> {
            app.focus = Some(control);
            let (layout, _) = frame(app, 120, 24);
            key(app, &layout, KeyCode::Enter, KeyModifiers::NONE)
        }
        fn escape(app: &mut AppState) {
            let (layout, _) = frame(app, 120, 24);
            key(app, &layout, KeyCode::Esc, KeyModifiers::NONE);
        }
        let root = fixture();
        // At 120 columns the panel is wide enough for all four buttons.
        let mut app = folder_app(root.path(), None);

        assert!(enter(&mut app, Control::FolderOptions).is_none());
        assert!(matches!(app.modal, Some(Modal::FolderOptions)));
        assert_eq!(app.focus, Some(Control::FolderOptionHidden));
        escape(&mut app);
        assert!(app.modal.is_none());

        // Retry shows while the root is missing. Once it is back the clock
        // stops, so only Retry can list it again.
        let moved = root.path().with_extension("moved");
        fs::rename(root.path(), &moved).unwrap();
        let mut clock = Duration::ZERO;
        poll_until(&mut app, &mut clock, |app| {
            app.folder.as_ref().unwrap().root_message().is_some()
        });
        // Every listing asked for has been answered and applied: the root
        // is still reported missing, and nothing else will list it.
        loop {
            answered(&app);
            app.folder_tick(clock);
            if !app.folder.as_ref().unwrap().root_listing {
                break;
            }
        }
        assert!(app.folder.as_ref().unwrap().root_message().is_some());
        fs::rename(&moved, root.path()).unwrap();
        fs::write(root.path().join("added.txt"), "").unwrap();
        assert!(frame(&mut app, 120, 24).0.contains(Control::FolderRetry));
        assert!(enter(&mut app, Control::FolderRetry).is_none());
        let deadline = crate::test_support::deadline();
        while !labels(&app).contains(&"added.txt".to_owned()) {
            assert!(Instant::now() < deadline, "{:?}", labels(&app));
            app.folder_tick(clock);
            std::thread::sleep(Duration::from_millis(2));
        }

        assert!(enter(&mut app, Control::FolderCollapse).is_none());
        assert!(app.folder.as_ref().unwrap().collapsed);
        assert_eq!(app.focus, Some(Control::Content));
        app.folder.as_mut().unwrap().set_collapsed(false);

        select_entry(&mut app, "README.md");
        assert!(enter(&mut app, Control::FolderAction(0)).is_none());
        assert_eq!(
            draft(&app).map(|(draft, ..)| draft),
            Some(Draft::New {
                folder: PathBuf::new(),
                kind: Kind::File
            })
        );
        escape(&mut app);
        assert!(draft(&app).is_none());
        select_entry(&mut app, "README.md");
        assert!(enter(&mut app, Control::FolderAction(1)).is_none());
        assert_eq!(
            draft(&app).map(|(draft, ..)| draft),
            Some(Draft::New {
                folder: PathBuf::new(),
                kind: Kind::Folder
            })
        );
        escape(&mut app);
        select_entry(&mut app, "b.txt");
        assert!(enter(&mut app, Control::FolderAction(2)).is_none());
        assert_eq!(
            draft(&app).map(|(draft, field, _)| (draft, field)),
            Some((Draft::Rename("b.txt".into()), "b.txt".to_owned()))
        );
        escape(&mut app);
        select_entry(&mut app, "b.txt");
        assert!(enter(&mut app, Control::FolderAction(3)).is_none());
        wait_ready(&mut app);
        assert!(matches!(
            delete_dialog(&app).survey.identity,
            Some(Ok(ref identity)) if !identity.folder
        ));
        escape(&mut app);
        assert!(app.modal.is_none());
        assert!(root.path().join("b.txt").exists());
    }

    /// Block until the lister has answered everything asked so far. The
    /// answers wait for the next tick to apply them.
    fn answered(app: &AppState) {
        app.folder.as_ref().unwrap().lister.pause().wait();
    }

    /// A folder renamed in the panel while its listing is still with the
    /// worker finishes listing under its new name, instead of showing
    /// `loading…` until the session is attached again. The worker is held
    /// so the listing is answered only after the rename.
    #[test]
    fn a_rename_while_a_listing_is_outstanding_still_lists_the_folder() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 24);
        answered(&app);
        app.folder_tick(Duration::ZERO);
        let held = app.folder.as_ref().unwrap().lister.pause();
        select_entry(&mut app, "src");
        key(&mut app, &layout, KeyCode::Right, KeyModifiers::NONE);
        assert!(has(&app, "  loading…"), "{:?}", labels(&app));
        key(&mut app, &layout, KeyCode::Char('r'), KeyModifiers::CONTROL);
        key(&mut app, &layout, KeyCode::Char('a'), KeyModifiers::CONTROL);
        type_text(&mut app, &layout, "code");
        let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        let Some(Intent::Editor(Action::FolderEntry(request))) = intent else {
            panic!("expected a rename request: {intent:?}");
        };
        fs::rename(root.path().join("src"), root.path().join("code")).unwrap();
        app.event(crate::editor::Event::FolderEntry(
            request.id,
            Ok(root.path().join("code")),
        ));
        // The worker answers the listing asked for under the old name, then
        // what the rename asked for.
        held.wait();
        answered(&app);
        app.folder_tick(Duration::ZERO);
        assert_eq!(
            labels(&app),
            [
                "code",
                "  lib",
                "  main.rs",
                "docs",
                ".env",
                "b.txt",
                "README.md"
            ]
        );
    }

    /// Shift+F10 with the selection scrolled out of view (the wheel) brings
    /// its row back and opens the menu below it; the wheel over the
    /// collapsed strip scrolls nothing.
    #[test]
    fn the_keyboard_menu_follows_a_selection_scrolled_out_of_view() {
        let root = fixture();
        for index in 0..60 {
            fs::write(root.path().join(format!("f{index:02}")), "").unwrap();
        }
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 14);
        select_entry(&mut app, "docs");
        let tree = layout.folder.unwrap().tree;
        let wheel = |app: &mut AppState, layout: &LayoutSnapshot, x| {
            mouse(app, layout, MouseEventKind::ScrollDown, x, tree.y + 2);
        };
        for _ in 0..10 {
            wheel(&mut app, &layout, tree.x + 2);
        }
        assert_eq!(app.folder.as_ref().unwrap().top, 30);
        let (layout, _) = frame(&mut app, 80, 14);
        key(&mut app, &layout, KeyCode::F(10), KeyModifiers::SHIFT);
        assert_eq!(app.folder.as_ref().unwrap().top, 0);
        assert_eq!(menu(&app).anchor.1, tree.y + 1, "below the first row");
        assert_eq!(
            menu(&app).target.map(|(path, _)| path),
            Some(PathBuf::from("docs"))
        );
        app.modal = None;

        app.folder.as_mut().unwrap().set_collapsed(true);
        let (layout, _) = frame(&mut app, 80, 14);
        wheel(&mut app, &layout, 0);
        assert_eq!(app.folder.as_ref().unwrap().top, 0);
    }

    /// A created entry that never gets a row (it was removed outside before
    /// its folder was listed again) is not awaited for ever: once that
    /// listing arrives without it, the selection is no longer waiting to
    /// jump to it should the name appear later.
    #[test]
    fn an_awaited_entry_missing_from_its_listing_is_given_up() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 80, 24);
        answered(&app);
        app.folder_tick(Duration::ZERO);
        select_entry(&mut app, "b.txt");
        app.input(Input::Command(Command::NewFolderFile), &layout);
        type_text(&mut app, &layout, "ghost.txt");
        let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        let Some(Intent::Editor(Action::FolderEntry(request))) = intent else {
            panic!("expected a create request: {intent:?}");
        };
        // The editor created it, and something removed it at once.
        app.event(crate::editor::Event::FolderEntry(
            request.id,
            Ok(root.path().join("ghost.txt")),
        ));
        assert!(app.folder.as_ref().unwrap().wanted.is_some());
        answered(&app);
        app.folder_tick(Duration::ZERO);
        assert!(app.folder.as_ref().unwrap().wanted.is_none());
        assert_eq!(selected(&app), "b.txt");
    }

    /// A listing of the parent read before a rename, and applied after its
    /// answer, still shows the old name. It must not make the renamed
    /// folder look vanished: that would collapse it with everything inside
    /// and save the loss. The listing the rename asks for replaces it.
    #[test]
    fn a_listing_read_before_a_rename_does_not_collapse_the_folder() {
        let root = fixture();
        let saved = FolderPanel {
            expanded: vec!["src".into(), "src/lib".into()],
            ..FolderPanel::default()
        };
        let mut app = folder_app(root.path(), Some(saved));
        let (layout, _) = frame(&mut app, 80, 24);
        answered(&app);
        app.folder_tick(Duration::ZERO);
        // The worker lists everything before the rename; the answers wait.
        app.input(Input::Command(Command::RefreshFolderPanel), &layout);
        answered(&app);
        select_entry(&mut app, "src");
        key(&mut app, &layout, KeyCode::Char('r'), KeyModifiers::CONTROL);
        key(&mut app, &layout, KeyCode::Char('a'), KeyModifiers::CONTROL);
        type_text(&mut app, &layout, "code");
        let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        let Some(Intent::Editor(Action::FolderEntry(request))) = intent else {
            panic!("expected a rename request: {intent:?}");
        };
        fs::rename(root.path().join("src"), root.path().join("code")).unwrap();
        app.event(crate::editor::Event::FolderEntry(
            request.id,
            Ok(root.path().join("code")),
        ));
        let tree = [
            "code",
            "  lib",
            "    mod.rs",
            "  main.rs",
            "docs",
            ".env",
            "b.txt",
            "README.md",
        ];
        let expanded = ["code", "code/lib"].map(PathBuf::from);
        // The stale answers arrive first, then the listing the rename
        // asked for.
        app.folder_tick(Duration::ZERO);
        assert_eq!(labels(&app), tree, "after the stale listing");
        assert_eq!(app.folder.as_ref().unwrap().state().expanded, expanded);
        answered(&app);
        app.folder_tick(Duration::ZERO);
        assert_eq!(labels(&app), tree);
        assert_eq!(app.folder.as_ref().unwrap().state().expanded, expanded);
    }

    /// L5: the input thread never waits for the file system and does a
    /// bounded amount of work per tick. Listings are answered on the worker,
    /// a tick applies at most [`REPLY_LIMIT`] of those that arrived and
    /// rebuilds the rows once for all of them, and with 250 expanded folders
    /// on screen a check is only scheduled by the tick and reads at most
    /// [`POLL_LIMIT`].
    ///
    /// The worker is held and released with [`Lister::pause`], so every
    /// step is ordered explicitly and nothing depends on timing.
    #[test]
    fn polling_is_bounded_and_off_the_input_thread() {
        let root = tempfile::tempdir().unwrap();
        let names: Vec<PathBuf> = (0..250)
            .map(|n| PathBuf::from(format!("d{n:03}")))
            .collect();
        for name in &names {
            fs::create_dir(root.path().join(name)).unwrap();
            fs::write(root.path().join(name).join("f"), "").unwrap();
        }
        let mut app = folder_app(root.path(), None);
        let loading = |app: &AppState| {
            let rows = app.folder.as_ref().unwrap().tree.rows();
            rows.iter()
                .filter(|row| row.kind == RowKind::Loading)
                .count()
        };
        // Nothing from attaching is still on its way.
        answered(&app);
        app.folder_tick(Duration::ZERO);

        // Expand every folder while the worker is held: the tick returns
        // with all of them still loading.
        let panel = app.folder.as_mut().unwrap();
        let held = panel.lister.pause();
        for name in &names {
            panel.set_expanded(name, true);
        }
        app.folder_tick(Duration::ZERO);
        assert_eq!(loading(&app), names.len());

        // All 250 listings are waiting: one tick takes a bounded share of
        // them and changes the rows once.
        held.wait();
        answered(&app);
        let revision = app.folder.as_ref().unwrap().tree.revision();
        app.folder_tick(Duration::ZERO);
        assert_eq!(loading(&app), names.len() - REPLY_LIMIT);
        assert_eq!(
            app.folder.as_ref().unwrap().tree.revision(),
            revision + 1,
            "one rebuild for the whole batch"
        );
        let ticks = (names.len() - REPLY_LIMIT).div_ceil(REPLY_LIMIT);
        for _ in 0..ticks {
            assert!(loading(&app) > 0);
            app.folder_tick(Duration::ZERO);
        }
        assert_eq!(loading(&app), 0, "the rest follows on the next ticks");

        // A check is scheduled by the tick and answered by the worker.
        let _ = frame(&mut app, 80, 600);
        let held = app.folder.as_ref().unwrap().lister.pause();
        let mut clock = POLL_INTERVAL;
        app.folder_tick(clock);
        let panel = app.folder.as_mut().unwrap();
        assert!(panel.checking, "the check is with the worker");
        assert_eq!(panel.last_check, Some(clock), "a check was sent");
        clock += POLL_INTERVAL;
        let due = panel.checks_due(clock);
        assert_eq!(due.len(), POLL_LIMIT);
        // Most recently seen first: the root is seen on every tick.
        assert_eq!(due[0].folder, PathBuf::new());
        // Nothing more is sent while a check is outstanding.
        app.folder_tick(clock);
        let panel = app.folder.as_ref().unwrap();
        assert!(panel.checking);
        assert_eq!(panel.last_check, Some(clock - POLL_INTERVAL));
        // Its listings (every folder was just created, so up to all of
        // them) and its end arrive over a bounded number of ticks.
        held.wait();
        answered(&app);
        let mut ticks = 0;
        while app.folder.as_ref().unwrap().checking {
            ticks += 1;
            assert!(ticks <= (POLL_LIMIT + 1).div_ceil(REPLY_LIMIT), "{ticks}");
            app.folder_tick(clock);
        }
    }

    /// F10. A visible link whose target returns becomes usable without a
    /// change to the folder holding it: checks resolve visible links again.
    #[test]
    fn polling_notices_a_repaired_link() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("project");
        let outside = fixture.path().join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink("../outside/target.txt", root.join("alias")).unwrap();
        // The root's listing must look settled, or every check lists it
        // again anyway.
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        fs::File::open(&root).unwrap().set_modified(old).unwrap();
        let mut app = folder_app(&root, None);
        let _ = frame(&mut app, 80, 24);
        let mark = |app: &AppState| match &app.folder.as_ref().unwrap().tree.rows()[0].kind {
            RowKind::Entry { mark, kind, .. } => (mark.clone(), *kind),
            other => panic!("{other:?}"),
        };
        assert!(matches!(mark(&app).0, Mark::Problem(_)), "{:?}", mark(&app));
        let mut clock = Duration::ZERO;
        idle_cycles(&mut app, &mut clock);
        fs::write(outside.join("target.txt"), "x").unwrap();
        poll_until(&mut app, &mut clock, |app| {
            mark(app) == (Mark::Link, Kind::File)
        });
        // And breaks again when the target goes.
        fs::remove_file(outside.join("target.txt")).unwrap();
        poll_until(&mut app, &mut clock, |app| {
            matches!(mark(app).0, Mark::Problem(_))
        });
    }

    /// F27 / T07. Bounded polling makes progress across batches: with more
    /// visible folders than one check takes, successive checks visit every
    /// one (the root in each), so a change at either end of the order shows
    /// without scrolling or re-expanding.
    #[test]
    fn bounded_polling_visits_every_visible_folder() {
        let root = tempfile::tempdir().unwrap();
        let names: Vec<PathBuf> = (0..250)
            .map(|n| PathBuf::from(format!("d{n:03}")))
            .collect();
        for name in &names {
            fs::create_dir(root.path().join(name)).unwrap();
        }
        let saved = FolderPanel {
            expanded: names.clone(),
            ..FolderPanel::default()
        };
        let mut app = folder_app(root.path(), Some(saved));
        let _ = frame(&mut app, 80, 600);
        // The selection alone, as the scheduler sends it.
        let mut clock = Duration::ZERO;
        let mut visited = std::collections::HashSet::new();
        let panel = app.folder.as_mut().unwrap();
        panel.schedule(clock);
        for _ in 0..2 {
            clock += POLL_INTERVAL;
            panel.schedule(clock);
            let due = panel.checks_due(clock);
            assert!(due.len() <= POLL_LIMIT);
            assert!(due.iter().any(|check| check.folder.as_os_str().is_empty()));
            visited.extend(due.into_iter().map(|check| check.folder));
        }
        assert_eq!(visited.len(), names.len() + 1, "two checks cover all");
        // End to end: changes inside the first and last folders show up with
        // the viewport still.
        app.folder_tick(clock);
        fs::write(root.path().join("d000/early-probe"), "x").unwrap();
        fs::write(root.path().join("d249/last-probe"), "x").unwrap();
        let deadline = crate::test_support::deadline();
        loop {
            let shown = labels(&app);
            if ["early-probe", "last-probe"]
                .iter()
                .all(|probe| shown.iter().any(|label| label.trim() == *probe))
            {
                break;
            }
            assert!(Instant::now() < deadline, "a probe never appeared");
            while app.folder.as_ref().unwrap().checking {
                assert!(Instant::now() < deadline, "check never finished");
                app.folder_tick(clock);
                std::thread::sleep(Duration::from_millis(2));
            }
            clock += POLL_INTERVAL;
            let _ = frame(&mut app, 80, 600);
            app.folder_tick(clock);
            settle(&mut app);
        }
    }

    /// New File and New Folder on a `loop` link are refused with the reason
    /// Enter gives: the link never expands, so no row could hold the name
    /// field, and an invisible field would only take the keyboard focus and
    /// then drop it into the document.
    #[test]
    fn new_on_a_loop_link_is_refused_with_the_reason() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        fs::write(root.join("a.txt"), "x").unwrap();
        std::os::unix::fs::symlink(".", root.join("loop")).unwrap();
        let mut app = folder_app(root, None);
        let (layout, _) = frame(&mut app, 80, 24);
        for command in [Command::NewFolderFile, Command::NewFolderDirectory] {
            app.status = StatusMessage::new(Severity::Info, "");
            select_entry(&mut app, "loop");
            app.input(Input::Command(command), &layout);
            assert!(draft(&app).is_none());
            assert_eq!(app.status.text(), "loop leads back to a folder above it.");
            let _ = frame(&mut app, 80, 24);
            app.folder_tick(Duration::ZERO);
            assert_eq!(app.focus, Some(Control::FolderTree));
            assert!(app.folder.as_ref().unwrap().state().expanded.is_empty());
        }
    }

    /// The context menu's entry vanished while the menu was open. New and
    /// Rename then have no row for the name field: nothing opens, the
    /// status line says why, and the vanished folder is not recorded as
    /// expanded.
    #[test]
    fn a_menu_for_a_vanished_entry_opens_no_name_field() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let mut clock = Duration::ZERO;
        let _ = frame(&mut app, 80, 24);
        app.folder_tick(clock);
        fs::remove_dir(root.path().join("docs")).unwrap();
        for item in [0, 1, 2] {
            // The menu's entry is the one that is gone.
            app.modal = Some(Modal::FolderMenu(Menu {
                target: Some(("docs".into(), Kind::Folder)),
                anchor: (2, 6),
                holds_root: false,
            }));
            app.focus = Some(Control::FolderMenuItem(item));
            poll_until(&mut app, &mut clock, |app| !has(app, "docs"));
            app.status = StatusMessage::new(Severity::Info, "");
            let (layout, _) = frame(&mut app, 80, 24);
            key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
            assert!(app.modal.is_none());
            assert!(draft(&app).is_none(), "item {item}");
            assert_eq!(app.status.text(), "docs no longer exists.");
            assert_eq!(app.focus, Some(Control::FolderTree));
            assert!(app.folder.as_ref().unwrap().state().expanded.is_empty());
        }
    }

    /// L1: links in the tree: italic name and a dim `→`, a red indicator
    /// and a status line reason for a broken link, `loop` for a folder
    /// leading back; opening keeps the link's path and Tab Details shows
    /// where it leads.
    #[test]
    fn links_display_explain_and_open_through_the_link() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        fs::create_dir(root.join("dir")).unwrap();
        fs::write(root.join("real.txt"), "x").unwrap();
        std::os::unix::fs::symlink("real.txt", root.join("link_file")).unwrap();
        std::os::unix::fs::symlink("dir", root.join("link_dir")).unwrap();
        std::os::unix::fs::symlink("missing.txt", root.join("broken")).unwrap();
        std::os::unix::fs::symlink(".", root.join("loop")).unwrap();
        let mut app = folder_app(root, None);
        assert_eq!(
            labels(&app),
            ["dir", "link_dir", "loop", "broken", "link_file", "real.txt"]
        );
        let (layout, buffer) = frame(&mut app, 80, 24);
        let tree = layout.folder.unwrap().tree;
        let y = |name: &str| {
            let index = app
                .folder
                .as_ref()
                .unwrap()
                .tree
                .index_of(Path::new(name))
                .unwrap();
            row_y(&layout, index)
        };
        let (file, broken, looped, plain, folder) = (
            y("link_file"),
            y("broken"),
            y("loop"),
            y("real.txt"),
            y("link_dir"),
        );
        assert!(line(&buffer, file, tree.width).starts_with("- link_file →"));
        let name = &buffer[(tree.x + 2, file)];
        assert!(name.modifier.contains(Modifier::ITALIC));
        let arrow = &buffer[(tree.x + 12, file)];
        assert_eq!(arrow.symbol(), "→");
        assert!(arrow.modifier.contains(Modifier::DIM));
        assert!(
            !buffer[(tree.x + 2, plain)]
                .modifier
                .contains(Modifier::ITALIC)
        );
        // A linked folder keeps the folder colors.
        assert_eq!(buffer[(tree.x, folder)].fg, crate::ui::ACCENT_ORANGE);
        assert_eq!(buffer[(tree.x + 2, folder)].fg, crate::ui::ACCENT_BLUE);
        assert_eq!(buffer[(tree.x, broken)].fg, Color::Red);
        assert!(line(&buffer, looped, tree.width).starts_with("> loop → loop"));

        // Selecting the broken link explains it once.
        app.focus = Some(Control::FolderTree);
        select_entry(&mut app, "broken");
        app.folder_tick(Duration::ZERO);
        assert_eq!(app.status.text(), "Broken link to missing.txt");
        app.message("other");
        app.folder_tick(Duration::ZERO);
        assert_eq!(app.status.text(), "other", "not repeated");
        assert!(key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE).is_none());
        assert_eq!(app.status.text(), "Broken link to missing.txt");
        // A loop does not expand.
        select_entry(&mut app, "loop");
        key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(app.status.text(), "loop leads back to a folder above it.");
        key(&mut app, &layout, KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(labels(&app).len(), 6);
        // Opening goes through the link's path.
        select_entry(&mut app, "link_file");
        let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        assert!(
            matches!(&intent, Some(Intent::Editor(Action::Open(path))) if *path == root.join("link_file")),
            "{intent:?}"
        );
        // Tab Details shows the link path and the resolved path.
        app.screen.path = Some(root.join("link_file"));
        app.focus = Some(Control::Content);
        app.input(Input::Command(Command::TabDetails), &layout);
        let details = app.tab_details();
        let real = fs::canonicalize(root.join("real.txt")).unwrap();
        assert!(
            details.starts_with(&format!(
                "{}\nResolved path: {}",
                root.join("link_file").display(),
                real.display()
            )),
            "{details}"
        );
        // F18: the same for the link tab while another tab is active, as
        // Details from the Tabs pane shows it.
        let mut link = TabSummary::sample(TabId(2), "link_file");
        link.path_hint = Some(root.join("link_file").to_string_lossy().into());
        link.path = Some(root.join("link_file"));
        app.screen.tabs = vec![TabSummary::sample(TabId(1), "real.txt"), link].into();
        app.screen.tab = Some(TabId(1));
        app.screen.path = Some(root.join("real.txt"));
        app.open_tab_details(Some(TabId(2)), None);
        let details = app.tab_details();
        assert!(
            details.starts_with(&format!(
                "{}\nResolved path: {}",
                root.join("link_file").display(),
                real.display()
            )),
            "{details}"
        );
    }

    /// Review: a poll that lists the parent after the editor renamed an
    /// expanded folder, but before its answer, keeps the folder's expanded
    /// state for the rename to carry over.
    #[test]
    fn a_poll_during_a_folder_rename_keeps_it_expanded() {
        let root = fixture();
        let saved = FolderPanel {
            expanded: vec!["src".into(), "src/lib".into()],
            ..FolderPanel::default()
        };
        let mut app = folder_app(root.path(), Some(saved));
        let mut clock = Duration::ZERO;
        let (layout, _) = frame(&mut app, 80, 24);
        app.folder_tick(clock);
        select_entry(&mut app, "src");
        key(&mut app, &layout, KeyCode::Char('r'), KeyModifiers::CONTROL);
        key(&mut app, &layout, KeyCode::Char('a'), KeyModifiers::CONTROL);
        type_text(&mut app, &layout, "code");
        let intent = key(&mut app, &layout, KeyCode::Enter, KeyModifiers::NONE);
        let Some(Intent::Editor(Action::FolderEntry(request))) = intent else {
            panic!("expected a rename request: {intent:?}");
        };
        fs::rename(root.path().join("src"), root.path().join("code")).unwrap();
        poll_until(&mut app, &mut clock, |app| has(app, "code"));
        app.event(crate::editor::Event::FolderEntry(
            request.id,
            Ok(root.path().join("code")),
        ));
        settle(&mut app);
        assert_eq!(
            app.folder.as_ref().unwrap().state().expanded,
            ["code", "code/lib"].map(PathBuf::from)
        );
        poll_until(&mut app, &mut clock, |app| has(app, "    mod.rs"));
    }

    /// Review: an open name field closes when the root goes missing.
    #[test]
    fn a_vanished_root_cancels_an_open_name_field() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("project");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("b.txt"), "").unwrap();
        let mut app = folder_app(&root, None);
        let mut clock = Duration::ZERO;
        let (layout, _) = frame(&mut app, 80, 24);
        select_entry(&mut app, "b.txt");
        key(&mut app, &layout, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert!(draft(&app).is_some());
        fs::rename(&root, parent.path().join("moved")).unwrap();
        poll_until(&mut app, &mut clock, |app| {
            app.folder.as_ref().unwrap().root_message().is_some()
        });
        assert!(draft(&app).is_none());
        assert!(app.status.text().starts_with("Folder not found: "));
        assert_eq!(app.focus, Some(Control::FolderTree));
    }

    /// A check of a server's folder costs others something: what is not on
    /// screen is left alone, and so is everything while the panel is closed.
    #[test]
    fn only_folders_on_screen_are_checked_on_a_server() {
        let root = tempfile::tempdir().unwrap();
        let names: Vec<PathBuf> = (0..60).map(|n| format!("d{n:02}").into()).collect();
        for name in &names {
            fs::create_dir(root.path().join(name)).unwrap();
        }
        let saved = FolderPanel {
            expanded: names.clone(),
            ..FolderPanel::default()
        };
        let mut app = folder_app(root.path(), Some(saved));
        let _ = frame(&mut app, 80, 24);
        let panel = app.folder.as_mut().unwrap();
        panel.there = Some(there());
        let folders = |due: Vec<tree::Check>| -> HashSet<PathBuf> {
            due.into_iter().map(|check| check.folder).collect()
        };
        let mut now = POLL_INTERVAL_THERE;
        panel.schedule(now);
        assert_eq!(panel.last_check, Some(now));
        let first = folders(panel.checks_due(now));
        assert!(first.contains(&names[0]) && first.len() < 30, "{first:?}");

        panel.top = 40;
        now += Duration::from_secs(1);
        panel.schedule(now);
        assert_eq!(panel.last_check, Some(now - Duration::from_secs(1)));
        let second = folders(panel.checks_due(now));
        assert!(second.contains(&names[40]) && !second.contains(&names[0]));

        panel.checking = false;
        panel.last_check = None;
        panel.set_collapsed(true);
        panel.schedule(now + POLL_INTERVAL_THERE);
        assert_eq!(panel.last_check, None);
    }

    /// The workers for a server answer in any order. What was asked for
    /// first does not replace what was asked for later.
    #[test]
    fn an_older_listing_does_not_replace_a_newer_one() {
        let root = tempfile::tempdir().unwrap();
        let mut app = folder_app(root.path(), None);
        let (answers, results) = std::sync::mpsc::channel();
        let panel = app.folder.as_mut().unwrap();
        panel.lister = tree::Lister::answered_by(results);
        for (request, name) in [(12, "new"), (11, "old"), (13, "newest")] {
            let entry = tree::Entry {
                name: name.into(),
                kind: Kind::File,
                link: None,
            };
            let listed = Ok(vec![entry].into());
            let reply = tree::Reply::Listed(request, PathBuf::new(), listed);
            answers.send(reply).unwrap();
            app.folder_tick(Duration::ZERO);
            let shown = if name == "old" { "new" } else { name };
            assert!(has(&app, shown), "{:?}", labels(&app));
            assert_eq!(labels(&app).len(), 1);
        }
    }

    /// The row of an entry is gone while the entry is being renamed. The
    /// selection waits for the new name, and for no longer than the answer.
    #[test]
    fn the_selection_waits_for_the_answer_of_a_rename() {
        let root = tempfile::tempdir().unwrap();
        let mut app = folder_app(root.path(), None);
        let (answers, results) = std::sync::mpsc::channel();
        let panel = app.folder.as_mut().unwrap();
        panel.there = Some(there());
        panel.lister = tree::Lister::answered_by(results);
        for (request, names) in [(11, ["b", "c"]), (12, ["c", "z"])] {
            let entry = |name: &str| tree::Entry {
                name: name.into(),
                kind: Kind::File,
                link: None,
            };
            let listed = Ok(vec![entry(names[0]), entry(names[1])].into());
            let reply = tree::Reply::Listed(request, PathBuf::new(), listed);
            answers.send(reply).unwrap();
            app.folder_tick(Duration::ZERO);
            let panel = app.folder.as_mut().unwrap();
            if request == 11 {
                panel.select(0);
                let from = "b".into();
                panel.sent = Some((7, Sent::Rename { from }));
            }
            assert_eq!(panel.selected, Some("b".into()));
        }
        app.folder_entry_done(7, Err("Not known.".into()));
        assert_eq!(app.folder.as_ref().unwrap().selected, Some("c".into()));
        assert_eq!(selected(&app), "c");
    }

    /// Save As starts in the folder of a server only for the tabs of its
    /// session. Another tab can be of another computer.
    #[test]
    fn a_folder_of_a_server_is_for_the_tabs_of_its_session() {
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let elsewhere = Some(TabId(2));
        assert_eq!(app.folder_save_root(elsewhere), Some(root.path().into()));
        app.folder.as_mut().unwrap().there = Some(there());
        assert_eq!(app.folder_save_root(elsewhere), None);
        assert_eq!(app.folder_save_root(None), None);
        let own = app.folder_save_root(Some(TabId(1)));
        assert_eq!(own, Some(root.path().into()));
    }

    /// Review: a folder whose listing failed is listed again by polling.
    #[test]
    fn failed_folders_are_polled_again() {
        let root = fixture();
        let saved = FolderPanel {
            expanded: vec!["docs".into()],
            ..FolderPanel::default()
        };
        let mut app = folder_app(root.path(), Some(saved));
        let _ = frame(&mut app, 80, 24);
        app.folder_tick(Duration::ZERO);
        let panel = app.folder.as_mut().unwrap();
        panel
            .tree
            .apply("docs".into(), Err("Permission denied".into()));
        let due = panel.checks_due(Duration::ZERO);
        assert!(
            due.iter()
                .any(|check| check.folder == Path::new("docs") && check.stamp.is_none()),
            "{due:?}"
        );
        fs::write(root.path().join("docs/back.md"), "").unwrap();
        let mut clock = Duration::ZERO;
        poll_until(&mut app, &mut clock, |app| has(app, "  back.md"));
    }

    /// S1, S5: Current session in a folder session carries the folder, the
    /// Replace All confirmation counts first and cannot be accepted until
    /// its count is complete, and then states what will change.
    #[test]
    fn replace_all_in_a_folder_session_counts_before_confirming() {
        use crate::editor::{
            Action,
            search::{Counts, Operation, Status},
        };
        let root = fixture();
        let mut app = folder_app(root.path(), None);
        let (layout, _) = frame(&mut app, 100, 30);
        app.command(Command::Replace, &layout);
        app.search.query.literal = "x".into();
        app.command(Command::ToggleSearchScope, &layout);
        assert!(app.search.all);
        assert_eq!(app.search.scope_label(), "Current session");
        let Some(Intent::Editor(Action::Search(count))) = app.command(Command::ReplaceAll, &layout)
        else {
            panic!("Replace All did not start a count");
        };
        assert_eq!(count.operation, Operation::List);
        assert_eq!(count.folder.as_ref().unwrap().root, root.path());
        let token = count.count.unwrap();
        let (layout, buffer) = frame(&mut app, 100, 30);
        let text: String = (0..30).map(|y| line(&buffer, y, 100)).collect();
        assert!(text.contains("Counting matches… 0 so far"), "{text}");
        assert!(text.contains("Unopened files open as tabs; one undo step each"));
        app.focus = Some(Control::Search(15));
        assert!(app.command(Command::Activate, &layout).is_none());
        assert!(
            matches!(app.modal, Some(Modal::ReplaceAll(_))),
            "not counted yet"
        );

        let mut screen = app.screen.clone();
        let mut status = Status::default();
        status.counted = Some((
            token,
            Counts {
                tabs: 1,
                tab_matches: 4,
                files: 7,
                file_matches: 38,
                complete: true,
                limited: None,
                only_tabs: false,
            },
        ));
        screen.search = std::sync::Arc::new(status);
        app.update(screen, false);
        let (_, buffer) = frame(&mut app, 100, 30);
        let text: String = (0..30).map(|y| line(&buffer, y, 100)).collect();
        assert!(
            text.contains("Replace 42 matches in 1 tab and 7 unopened files?"),
            "{text}"
        );
        assert!(!text.contains("Searched the first"), "{text}");
        // A count stopped at the file limit says so, and can still be
        // confirmed.
        let mut screen = app.screen.clone();
        let mut status = Status::default();
        status.counted = Some((
            token,
            Counts {
                tabs: 1,
                tab_matches: 4,
                files: 7,
                file_matches: 38,
                complete: true,
                limited: Some(crate::editor::search::folder::Limit::Walked),
                only_tabs: false,
            },
        ));
        screen.search = std::sync::Arc::new(status);
        app.update(screen, false);
        let (layout, buffer) = frame(&mut app, 100, 30);
        let text: String = (0..30).map(|y| line(&buffer, y, 100)).collect();
        assert!(
            text.contains("Replace 42 matches in 1 tab and 7 unopened files?"),
            "{text}"
        );
        assert!(
            text.contains("Searched the first 100,000 files; later files are not changed."),
            "{text}"
        );
        app.focus = Some(Control::Search(15));
        let Some(Intent::Editor(Action::Search(replace))) = app.command(Command::Activate, &layout)
        else {
            panic!("confirmation was not accepted");
        };
        assert_eq!(replace.operation, Operation::ReplaceAll);
        assert!(replace.all && replace.folder.is_some() && replace.count.is_none());
    }
}
