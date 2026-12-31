//! Open Remote, step 1: pick a server or type an address.
//!
//! Step 2 lists the files of that server in the dialog of Open, which has the
//! server as its [`Place`]. A login goes on while the dialog is on screen. The
//! dialog has the only wish for it, so that it ends when the dialog closes, or
//! when the user goes on to something else before the login is through.

use super::*;
use crate::{
    picker::{Field, FieldEdit as Edit, Goal, Place, Request},
    ssh::{
        address::{self, Kind, Server},
        connections::{Asked, Hold, State},
        hosts::Host,
        schedule::Cause,
    },
};
use std::{ffi::OsStr, sync::OnceLock};

/// A server that can be picked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Row {
    pub(crate) name: String,
    /// `[USER@]HOST[:PORT]`, as far as it is known without asking `ssh`.
    pub(crate) address: String,
    pub(crate) kind: Kind,
}

/// A login that the dialog waits for.
#[derive(Clone, Debug)]
struct Login {
    generation: u64,
    /// The login ends when nobody waits for it any more.
    _asked: Arc<Asked>,
    place: Place,
    /// What to go on with after it.
    goal: Goal,
    /// The file or folder to open, or that the home folder is to be shown.
    result: Option<Result<picker::Outcome, String>>,
}

/// Step 1 of Open Remote, and of Follow Remote File.
#[derive(Clone, Debug)]
pub(crate) struct Dialog {
    /// Whether it opens what is picked, or follows it.
    pub(crate) mode: picker::Mode,
    pub(crate) rows: Vec<Row>,
    pub(crate) highlight: usize,
    pub(crate) top: usize,
    pub(crate) address: Field,
    /// Enter and Open are about the address, not about the list.
    pub(crate) is_typed: bool,
    /// The hosts of the ssh config, once the thread that reads them has them.
    hosts: Arc<OnceLock<Vec<Host>>>,
    /// The hosts are among the rows.
    pub(crate) is_read: bool,
    /// The server to select as soon as it is listed.
    wanted: Option<String>,
    login: Option<Login>,
    /// The last login. It stays when a file did not open, for the next try.
    hold: Option<Hold>,
    /// A login was given up, which the worker does not know yet.
    gave_up: bool,
    click: Option<(usize, u16, Instant)>,
    /// Changes with the rows, so that a press never lands on another server.
    pub(crate) revision: u64,
}

impl Dialog {
    /// Whether it is about a file to follow.
    pub(crate) fn follows(&self) -> bool {
        self.mode == picker::Mode::Follow
    }

    /// What the dialog waits for.
    pub(crate) fn waits_for(&self) -> Option<String> {
        let login = self.login.as_ref()?;
        let remote = login.place.remote()?;
        let server = remote.name();
        Some(match (remote.waits_for(), login.goal.name()) {
            (Some(text), _) => text,
            (None, Some(name)) => format!("Opening {name} from {server}…"),
            (None, None) => format!("Connecting to {server}…"),
        })
    }

    /// What an address without a path gets, while one is in the field.
    pub(crate) fn opens_home(&self) -> Option<String> {
        let text = OsStr::new(self.address.text.trim());
        if !address::is_address(text) {
            return None;
        }
        let address = address::parse(text).ok()?;
        let opens = || {
            let server = &address.name;
            let does = if self.follows() { "lists" } else { "opens" };
            format!("No path given: {does} your home folder on {server}.")
        };
        address.path.is_none().then(opens)
    }

    /// What Enter opens: the address, or this server of the list.
    fn choice(&self) -> Result<usize, String> {
        if self.is_typed {
            Err(self.address.text.clone())
        } else {
            Ok(self.highlight)
        }
    }

    /// End the login when it is for another choice than `before`.
    fn has_chosen(&mut self, before: &Result<usize, String>) {
        if self.choice() != *before {
            self.gave_up |= self.give_up();
        }
    }

    /// End the login that goes on. Whether there was one.
    fn give_up(&mut self) -> bool {
        if self.login.take().is_none() {
            return false;
        }
        let is_through = |hold: &Hold| matches!(hold.state(), State::LoggedIn(..));
        self.hold = self.hold.take().filter(is_through);
        true
    }

    /// The first row on screen.
    pub(crate) fn list_start(&self, rows: u16) -> usize {
        let last = usize::from(rows.saturating_sub(1));
        self.top
            .min(self.highlight)
            .max(self.highlight.saturating_sub(last))
    }

    fn list(&mut self, rows: Vec<Row>) {
        let selected = self.wanted.clone();
        let selected = selected.or_else(|| Some(self.rows.get(self.highlight)?.name.clone()));
        let place = rows
            .iter()
            .position(|row| Some(&row.name) == selected.as_ref());
        if place.is_some() {
            self.wanted = None;
        }
        self.highlight = place.unwrap_or(0);
        self.rows = rows;
        self.click = None;
        self.revision = self.revision.wrapping_add(1);
    }
}

/// What the Address field is told for anything else.
pub(crate) const NO_ADDRESS: &str = "Must be ssh://, http:// or https://.";

/// What it is told when it is to name a folder and is a web address.
const NO_FOLDER: &str = "Only an ssh:// address can name a folder.";

/// What it is told when a file is to be followed and it is a web address.
const NO_FOLLOWING: &str = "Follow needs an ssh:// address. For HTTP(S), open the address and use \
                            Poll Remote Tab.";

/// The address in the Path of a server's files. A path there starts with `/`, or
/// goes on from the folder, whose names seldom look like one.
pub(super) fn address_in(dialog: &picker::Dialog) -> Option<String> {
    let text = dialog.field.text.trim();
    let is_address = is_http(text) || address::is_address(OsStr::new(text));
    (is_address && !dialog.mode.destination())
        .then(|| dialog.remote())
        .flatten()
        .map(|_| text.to_owned())
}

/// Whether a text is an address that ede fetches over HTTP(S).
pub(crate) fn is_http(text: &str) -> bool {
    let starts = |scheme: &str| {
        let start = text.get(..scheme.len());
        start.is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    };
    starts("http://") || starts("https://")
}

impl AppState {
    /// The server of the session on screen.
    pub(crate) fn session_server(&self) -> Option<&Server> {
        self.screen.session.as_ref()?.server.as_ref()
    }

    /// The files of this server for a dialog. Logs in, unless ede is connected,
    /// or was and tries again by itself.
    fn place_on(&self, server: &Server) -> Option<Place> {
        let hold = self.connections.as_ref()?.hold(server);
        hold.login();
        hold.restart(Cause::Session);
        Some(Place::server(hold))
    }

    /// The files of the server that the session of `tab` is on. A tab that is
    /// not on screen can be in another session.
    pub(super) fn place_of(&self, tab: Option<TabId>) -> Option<Place> {
        self.place_on(self.tab_server(tab)?)
    }

    /// Open Remote, or Follow Remote File. A session on a server shows its files
    /// at once.
    pub(super) fn open_remote(&mut self, mode: picker::Mode) -> Option<Intent> {
        if self.modal.is_none() {
            self.opener = self.focus;
        }
        if let Some(place) = self.place_of(self.screen.tab) {
            let folder = self.remote_folder(self.screen.tab);
            return self.open_files_of(place, folder, mode);
        }
        self.pick_server(None, mode);
        None
    }

    /// The folder of a tab's file on the server of its session. No path, which
    /// stands for the home folder, when the tab has no file there.
    pub(super) fn remote_folder(&self, tab: Option<TabId>) -> PathBuf {
        let path = if tab == self.screen.tab {
            self.screen.path.as_ref()
        } else {
            let mut tabs = self.screen.tabs.iter();
            let shown = tabs.find(|summary| Some(summary.id) == tab);
            let shown = shown.and_then(|summary| summary.path.as_ref());
            shown.or_else(|| self.hidden_tab(tab)?.path.as_ref())
        };
        let folder = path.and_then(|path| path.parent());
        folder.map(Path::to_owned).unwrap_or_default()
    }

    /// Step 1, with the server of this name selected.
    fn pick_server(&mut self, wanted: Option<String>, mode: picker::Mode) {
        self.reset_path_field();
        let hosts = Arc::<OnceLock<Vec<Host>>>::default();
        if let Some(ssh) = self.ssh.clone() {
            let found = hosts.clone();
            let thread = thread::Builder::new().name("ede-ssh-hosts".into());
            let read = move || {
                let _ = found.set(ssh.hosts());
            };
            if thread.spawn(read).is_err() {
                let _ = hosts.set(Vec::new());
            }
        } else {
            let _ = hosts.set(Vec::new());
        }
        let mut dialog = Dialog {
            mode,
            rows: Vec::new(),
            highlight: 0,
            top: 0,
            address: Field::empty(usize::MAX),
            is_typed: false,
            hosts,
            is_read: false,
            wanted,
            login: None,
            hold: None,
            gave_up: false,
            click: None,
            revision: 0,
        };
        dialog.list(self.server_rows(&[]));
        self.focus = Some(if dialog.rows.is_empty() {
            Control::PathField
        } else {
            Control::ServerList
        });
        self.modal = Some(Modal::OpenRemote(Box::new(dialog)));
        self.poll_open_remote();
    }

    /// The servers to pick from, as the Targets page of Settings lists them.
    fn server_rows(&self, hosts: &[Host]) -> Vec<Row> {
        let targets = &self.settings.applied.ssh.targets;
        let is_target = |host: &&Host| targets.iter().any(|target| target.name == host.name);
        let rows = targets.iter().map(|target| Row {
            name: target.name.clone(),
            address: settings_ui::target_text(target, hosts),
            kind: Kind::Target,
        });
        let hosts = hosts.iter().filter(|host| !is_target(host));
        let hosts = hosts.map(|host| Row {
            name: host.name.clone(),
            address: host.address(),
            kind: Kind::Host,
        });
        rows.chain(hosts).collect()
    }

    /// Notice a login that leads nowhere, and list the hosts of the ssh config
    /// once they are read.
    pub(super) fn poll_open_remote(&mut self) {
        let Some(Modal::OpenRemote(dialog)) = &mut self.modal else {
            return;
        };
        // A server that ede was connected to before: the worker would wait for
        // a Reconnect. Open is that here.
        if let Some(hold) = dialog.login.as_ref().and_then(|login| login.place.hold())
            && let State::Away(away) = hold.state()
            && away.rests()
        {
            let text = format!("Not connected to {}: {}", hold.server().name, away.text());
            dialog.gave_up |= dialog.give_up();
            self.field_message(&text);
        }
        let Some(Modal::OpenRemote(dialog)) = &self.modal else {
            return;
        };
        // The targets are in the settings, which can still be on their way.
        if dialog.is_read || self.settings.starting {
            return;
        }
        let Some(hosts) = dialog.hosts.get() else {
            return;
        };
        let rows = self.server_rows(hosts);
        let Some(Modal::OpenRemote(dialog)) = &mut self.modal else {
            return;
        };
        dialog.is_read = true;
        let was_empty = dialog.rows.is_empty();
        dialog.list(rows);
        // The list has the focus from the start when it has something.
        if was_empty
            && !dialog.rows.is_empty()
            && dialog.address.text.is_empty()
            && !dialog.is_typed
            && self.focus == Some(Control::PathField)
        {
            self.focus = Some(Control::ServerList);
        }
        self.dirty = true;
    }

    /// Step 2: the files of this server, from this folder on.
    fn open_files_of(
        &mut self,
        place: Place,
        folder: PathBuf,
        mode: picker::Mode,
    ) -> Option<Intent> {
        self.reset_path_field();
        self.conflict_copy = None;
        self.path_tab = None;
        self.guarded_path = None;
        let dialog = picker::Dialog::on(place, folder.clone(), mode);
        self.modal = Some(Modal::Open(Box::new(dialog)));
        self.focus = Some(Control::PickerList);
        self.request_picker(picker::Operation::Browse {
            directory: folder,
            page: picker::Browse::First,
            prefix: None,
            enter: true,
        })
    }

    /// Back from the files of a server to step 1.
    pub(super) fn change_server(&mut self) -> Option<Intent> {
        let Some(Modal::Open(dialog)) = &self.modal else {
            return None;
        };
        let (name, mode) = (dialog.remote()?.name().to_owned(), dialog.mode);
        self.revoke_picker();
        self.pick_server(Some(name), mode);
        Some(Intent::CancelPicker)
    }

    /// An address in the Path of step 2 is one for step 1.
    pub(super) fn open_address(&mut self, address: String, is_folder: bool) -> Option<Intent> {
        let cancel = self.change_server();
        let Some(Modal::OpenRemote(dialog)) = &mut self.modal else {
            return cancel;
        };
        let _ = dialog.address.edit(Edit::Text(address));
        dialog.is_typed = true;
        self.focus = Some(Control::PathField);
        self.submit_address(is_folder).or(cancel)
    }

    /// Log in to a server for step 2, or for what the address names.
    fn log_in(&mut self, server: &Server, goal: Goal) -> Option<Intent> {
        let Some(connections) = &self.connections else {
            self.field_message("SSH is not available");
            return None;
        };
        // Whoever picks a server wants to log in to it, and answers what it
        // asks. That is so for one that ede was connected to before, too.
        let hold = connections.hold(server);
        let asked = Arc::new(hold.ask());
        let place = Place::server(hold.clone());
        self.picker_generation = self.picker_generation.wrapping_add(1);
        let generation = self.picker_generation;
        let Some(Modal::OpenRemote(dialog)) = &mut self.modal else {
            return None;
        };
        dialog.gave_up = false;
        dialog.hold = Some(hold);
        dialog.login = Some(Login {
            generation,
            _asked: asked,
            place: place.clone(),
            goal: goal.clone(),
            result: None,
        });
        self.field_error = None;
        self.dirty = true;
        Some(Intent::Picker(Request {
            generation,
            place,
            operation: picker::Operation::LogIn(goal),
        }))
    }

    /// Give up a login that goes on. Whether there was one.
    pub(super) fn cancel_login(&mut self) -> bool {
        let Some(Modal::OpenRemote(dialog)) = &mut self.modal else {
            return false;
        };
        let was_there = dialog.give_up();
        self.dirty |= was_there;
        was_there
    }

    /// The login has ended.
    pub(super) fn login_reply(&mut self, reply: picker::Reply) {
        if let Some(Modal::OpenRemote(dialog)) = &mut self.modal
            && let Some(login) = &mut dialog.login
            && login.generation == reply.generation
        {
            login.result = Some(reply.result);
            self.dirty = true;
        }
    }

    /// Go on after a login: to the file or folder, or to the files.
    pub(super) fn finish_login(&mut self) -> Option<Intent> {
        let Some(Modal::OpenRemote(dialog)) = &mut self.modal else {
            return None;
        };
        if std::mem::take(&mut dialog.gave_up) {
            return Some(Intent::CancelPicker);
        }
        let mode = dialog.mode;
        let login = dialog.login.take_if(|login| login.result.is_some())?;
        match login.result? {
            Ok(picker::Outcome::Remote(path, leads_to)) => {
                self.open_on(login.place.hold()?.clone(), path, leads_to, mode)
            }
            // Only a file can be followed. One in the folder can be meant.
            Ok(picker::Outcome::Folder(path)) if mode == picker::Mode::Follow => {
                self.open_files_of(login.place, path, mode)
            }
            Ok(picker::Outcome::Folder(path)) => self.open_folder(&login.place, path),
            Ok(_) => self.open_files_of(login.place, PathBuf::new(), mode),
            Err(error) => {
                self.field_message(&error);
                None
            }
        }
    }

    /// Close the dialog and open or follow a file of a server, whose path leads
    /// to `leads_to` there.
    pub(super) fn open_on(
        &mut self,
        hold: Hold,
        path: PathBuf,
        leads_to: PathBuf,
        mode: picker::Mode,
    ) -> Option<Intent> {
        self.modal = None;
        self.field_paste = None;
        self.field_submit = None;
        self.tab_change(if mode == picker::Mode::Follow {
            Action::FollowOnServer(hold, path)
        } else {
            Action::OpenOnServer(hold, path, leads_to)
        })
    }

    /// Close the dialog and open a folder of the place that it lists, in a new
    /// session.
    pub(super) fn open_folder(&mut self, place: &Place, path: PathBuf) -> Option<Intent> {
        self.modal = None;
        self.field_paste = None;
        self.field_submit = None;
        // Opening a folder switches sessions: Find and the paste target belong
        // to the session being left.
        self.close_search();
        self.revoke_clipboard_target();
        self.tab_change(match place.hold() {
            None => Action::OpenFolder(path),
            Some(hold) => Action::OpenFolderOnServer(hold.clone(), path),
        })
    }

    /// Enter or Open: use the address, or the selected server.
    pub(super) fn submit_open_remote(&mut self) -> Option<Intent> {
        let Some(Modal::OpenRemote(dialog)) = &self.modal else {
            return None;
        };
        if !dialog.is_typed {
            let row = dialog.rows.get(dialog.highlight)?;
            let server = Server::picked(&row.name, row.kind);
            return self.log_in(&server, Goal::Files);
        }
        self.submit_address(false)
    }

    /// Open Folder: the folder that the address names. Without an address the
    /// selected server is to be opened, whose folders come next.
    fn open_address_folder(&mut self) -> Option<Intent> {
        let Some(Modal::OpenRemote(dialog)) = &mut self.modal else {
            return None;
        };
        if dialog.address.text.trim().is_empty()
            && self.field_paste.is_none()
            && !dialog.rows.is_empty()
        {
            dialog.is_typed = false;
            return self.submit_open_remote();
        }
        let before = dialog.choice();
        dialog.is_typed = true;
        dialog.has_chosen(&before);
        self.submit_address(true)
    }

    /// Use the address, for the folder that it names or for whatever it names.
    fn submit_address(&mut self, is_folder: bool) -> Option<Intent> {
        let Some(Modal::OpenRemote(dialog)) = &self.modal else {
            return None;
        };
        if let Some(pending) = &mut self.field_paste {
            pending.submit = true;
            return None;
        }
        let text = dialog.address.text.trim().to_owned();
        let follows = dialog.follows();
        if is_http(&text) && (is_folder || follows) {
            self.field_message(if follows { NO_FOLLOWING } else { NO_FOLDER });
            return None;
        }
        if is_http(&text) && self.waits() {
            // Nobody could see the tab. A file of a server connects the session.
            let server = self.session_server();
            let name = server.map_or("the server", |server| &server.name);
            self.field_message(&format!("Not connected to {name}. Use Reconnect."));
            return None;
        }
        if is_http(&text) {
            return match self.remote_request(&text) {
                Ok(request) => {
                    self.modal = None;
                    self.focus = Some(Control::Content);
                    self.dirty = true;
                    Some(Intent::Editor(Action::OpenUrl(Box::new(request))))
                }
                Err(error) => {
                    self.field_message(&error);
                    None
                }
            };
        }
        if !address::is_address(OsStr::new(&text)) {
            self.field_message(NO_ADDRESS);
            return None;
        }
        let address = match address::parse(OsStr::new(&text)) {
            Ok(address) => address,
            Err(error) => {
                self.field_message(&error);
                return None;
            }
        };
        let goal = match address.path.clone() {
            Some(path) if !is_folder => Goal::Open(path),
            None if follows => Goal::Files,
            path => Goal::Folder(path.unwrap_or_default()),
        };
        let listed = dialog.rows.iter().find(|row| row.name == address.name);
        let kind = match listed {
            Some(row) => row.kind,
            None if dialog.is_read => Kind::Other,
            None => self.connections.as_ref()?.kind(&address.name)?,
        };
        self.log_in(&address.server(kind), goal)
    }

    /// Whether typed text goes into the Address field.
    pub(super) fn address_focused(&self) -> bool {
        self.focus == Some(Control::PathField) && matches!(self.modal, Some(Modal::OpenRemote(_)))
    }

    /// Text that is typed or pasted while the list has the focus is an address.
    pub(super) fn focus_address(&mut self) -> bool {
        let Some(Modal::OpenRemote(dialog)) = &mut self.modal else {
            return false;
        };
        if !matches!(self.focus, Some(Control::PathField | Control::ServerList)) {
            return false;
        }
        dialog.is_typed = true;
        self.focus = Some(Control::PathField);
        true
    }

    pub(super) fn address_edit(&mut self, edit: Edit) -> bool {
        let Some(Modal::OpenRemote(dialog)) = &mut self.modal else {
            return false;
        };
        let before = dialog.choice();
        let result = dialog.address.edit(edit);
        dialog.is_typed = true;
        dialog.has_chosen(&before);
        self.field_error = result.err().map(Into::into);
        self.dirty = true;
        result.is_ok()
    }

    /// Put the caret where the field was clicked, `cell` cells into it.
    pub(super) fn address_click(&mut self, cell: u16, width: u16) {
        self.focus = Some(Control::PathField);
        if let Some(Modal::OpenRemote(dialog)) = &self.modal {
            let offset = dialog.address.hit(usize::from(cell), usize::from(width));
            self.edit_field(FieldEdit::Picker(Edit::Click(offset)));
        }
    }

    /// Select a server. The second click on it logs in.
    pub(super) fn server_click(&mut self, row: usize, line: u16) -> Option<Intent> {
        let Some(Modal::OpenRemote(dialog)) = &mut self.modal else {
            return None;
        };
        if row >= dialog.rows.len() {
            return None;
        }
        let now = Instant::now();
        let is_second = dialog.click.take().is_some_and(|(first, y, at)| {
            (first, y) == (row, line) && now.duration_since(at) <= CLICK_INTERVAL
        });
        let before = dialog.choice();
        dialog.highlight = row;
        dialog.is_typed = false;
        dialog.has_chosen(&before);
        dialog.click = (!is_second).then_some((row, line, now));
        self.focus = Some(Control::ServerList);
        self.dirty = true;
        if is_second {
            return self.submit_open_remote();
        }
        None
    }

    pub(super) fn open_remote_command(
        &mut self,
        command: Command,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        layout.overlay?;
        let is_field = self.address_focused();
        let Some(Modal::OpenRemote(dialog)) = &mut self.modal else {
            return None;
        };
        let edit = match command {
            Command::Tab | Command::FocusNext | Command::FocusPrevious => {
                self.focus = layout.next(self.focus, command == Command::FocusPrevious);
                match self.focus {
                    Some(Control::PathField) => dialog.is_typed = true,
                    Some(Control::ServerList) => dialog.is_typed = false,
                    _ => {}
                }
                self.dirty = true;
                return None;
            }
            Command::Activate | Command::Newline => {
                return match self.focus? {
                    Control::PathCancel => self.command(Command::Cancel, layout),
                    Control::PathField | Control::ServerList | Control::PickerOpen => {
                        self.submit_open_remote()
                    }
                    Control::PickerOpenFolder => self.open_address_folder(),
                    _ => None,
                };
            }
            Command::Move(
                movement @ (Movement::Up | Movement::Down | Movement::PageUp | Movement::PageDown),
                _,
            ) => {
                let page = isize::from(layout.list_rows() as i16);
                let delta = match movement {
                    Movement::Up => -1,
                    Movement::Down => 1,
                    Movement::PageUp => -page,
                    _ => page,
                };
                self.select_server(delta);
                return None;
            }
            Command::Backspace => Edit::Backspace,
            Command::Delete => Edit::Delete,
            Command::SelectAll => Edit::SelectAll,
            Command::Move(Movement::Left, _) => Edit::Left,
            Command::Move(Movement::Right, _) => Edit::Right,
            Command::Move(Movement::Home | Movement::Start, _) => Edit::Home,
            Command::Move(Movement::End | Movement::Finish, _) => Edit::End,
            _ => return None,
        };
        if is_field {
            self.edit_field(FieldEdit::Picker(edit));
        }
        None
    }

    /// Move the selection, which goes back to the list when it was elsewhere.
    pub(super) fn select_server(&mut self, delta: isize) {
        let Some(Modal::OpenRemote(dialog)) = &mut self.modal else {
            return;
        };
        if dialog.rows.is_empty() {
            return;
        }
        let before = dialog.choice();
        let was_there = !dialog.is_typed;
        if was_there {
            let last = dialog.rows.len() - 1;
            dialog.highlight = dialog.highlight.saturating_add_signed(delta).min(last);
        }
        dialog.is_typed = false;
        dialog.has_chosen(&before);
        dialog.click = None;
        self.focus = Some(Control::ServerList);
        self.dirty = true;
    }
}
