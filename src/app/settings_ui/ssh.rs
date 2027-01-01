//! The SSH pages of Settings: what they list, what the keys and the pointer do
//! there, and what an edit changes in the draft.
//!
//! The three pages in the sidebar are lists of rows of different kinds, and
//! some rows open a page of their own: a target, its further options, and the
//! values that `ssh` would use for it. A [`View`] is one such page, a [`Spot`]
//! a row that the cursor can be on, and a [`Row`] a line on the screen. How the
//! rows are laid out and drawn is in `crate::ui::ssh`.
//!
//! **Test** logs in to a target, see [`super::test_login`].
//!
//! What needs `ssh` or a file of the user is asked on a thread of its own:
//! the hosts of the ssh config, whether there is an `ssh` that ede can use, and
//! the values in effect. [`AppState::poll_ssh`] takes the answers in.

use super::{
    Button, Control, Draft, Group, LayoutSnapshot, Operation, Page, Section,
    test_login::{News, Test},
};
use crate::{
    app::AppState,
    command::Movement,
    settings::{Revision, Scalar, describe_refusal},
    ssh::{
        Answer, Ssh,
        hosts::Host,
        options::{
            Config, JUMP_HOST, KEY_FILE, Options, Origin, Part, Scope, Slot, TARGETS, Target,
            check_host, check_key, check_name, check_user, parse_port, same_key,
        },
        probe::{NO_ANSWER, Refusal},
        secret::Owner,
    },
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, TryRecvError, channel},
    },
    thread,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// A page of the SSH section that is listed in the sidebar.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SshPage {
    /// The targets that ede stores, and the hosts of the user's ssh config.
    Targets,
    /// Options for every connection.
    Options,
    /// When a silent connection is dropped.
    Connection,
}

impl SshPage {
    /// Every page, in sidebar order.
    pub(crate) const ALL: [Self; 3] = [Self::Targets, Self::Options, Self::Connection];

    /// Sidebar and breadcrumb label.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Targets => "Targets",
            Self::Options => "Global Options",
            Self::Connection => "Connection",
        }
    }

    const fn view(self) -> View {
        match self {
            Self::Targets => View::Targets,
            Self::Options => View::Global,
            Self::Connection => View::Connection,
        }
    }
}

/// What a page is about: a target that ede stores or a host of the ssh config,
/// by its place in the list.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Of {
    Target(usize),
    Host(usize),
}

/// One page of the SSH section.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum View {
    /// Both lists of targets.
    #[default]
    Targets,
    /// A target that ede stores.
    Target(usize),
    /// A host of the ssh config that is not stored by ede.
    Host(usize),
    /// The options of a target that have no row on its page.
    More(usize),
    /// The values that `ssh` would use, the most important ones.
    Effect(Of),
    /// All of them.
    All(Of),
    /// The options for every connection.
    Global,
    /// The general drop time.
    Connection,
}

impl View {
    /// The page this one was opened from, and the row that opens it. `None` for
    /// the pages in the sidebar.
    const fn parent(self) -> Option<(Self, Spot)> {
        Some(match self {
            Self::Targets | Self::Global | Self::Connection => return None,
            Self::Target(index) => (Self::Targets, Spot::Target(index)),
            Self::Host(index) => (Self::Targets, Spot::Host(index)),
            Self::More(index) => (Self::Target(index), Spot::More),
            Self::Effect(Of::Target(index)) => (Self::Target(index), Spot::Effect),
            Self::Effect(Of::Host(index)) => (Self::Host(index), Spot::Effect),
            Self::All(of) => (Self::Effect(of), Spot::All),
        })
    }

    /// The target or host this page belongs to.
    const fn of(self) -> Option<Of> {
        match self {
            Self::Target(index) | Self::More(index) => Some(Of::Target(index)),
            Self::Host(index) => Some(Of::Host(index)),
            Self::Effect(of) | Self::All(of) => Some(of),
            Self::Targets | Self::Global | Self::Connection => None,
        }
    }

    /// Whether the page has the Test button.
    const fn tests(self) -> bool {
        matches!(self, Self::Target(_) | Self::Host(_))
    }

    /// Whether the page shows what `ssh` answered.
    const fn asks(self) -> bool {
        matches!(self, Self::Effect(_) | Self::All(_))
    }
}

/// A row with one value on a target's page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Field {
    /// The name of the target.
    Name,
    /// Its host name or address.
    Host,
    /// Its port.
    Port,
    /// The user to log in as.
    User,
    /// Its own drop time.
    DropAfter,
    /// The first value of this ssh option.
    Option(&'static str),
}

/// The rows of a target's page, by heading.
const FIELDS: [(&str, &[Field]); 4] = [
    (
        "Server",
        &[Field::Name, Field::Host, Field::Port, Field::User],
    ),
    (
        "Keys and identity",
        &[
            Field::Option(KEY_FILE),
            Field::Option(JUMP_HOST),
            Field::Option("UserKnownHostsFile"),
            Field::Option("StrictHostKeyChecking"),
        ],
    ),
    (
        "Algorithms",
        &[
            Field::Option("Ciphers"),
            Field::Option("KexAlgorithms"),
            Field::Option("HostKeyAlgorithms"),
            Field::Option("MACs"),
            Field::Option("PubkeyAcceptedAlgorithms"),
        ],
    ),
    ("Connection", &[Field::DropAfter]),
];

/// The option with a row of its own that `key` is, if any.
fn own_row(key: &str) -> Option<Field> {
    let fields = FIELDS.iter().flat_map(|(_, fields)| *fields).copied();
    fields
        .into_iter()
        .find(|field| matches!(field, Field::Option(option) if same_key(option, key)))
}

impl Field {
    const fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Host => "Host",
            Self::Port => "Port",
            Self::User => "User",
            Self::DropAfter => Scalar::DropSilent.label(),
            // The two options that are easier known by another name.
            Self::Option(key) => match key.as_bytes() {
                b"IdentityFile" => "Key file",
                b"ProxyJump" => "Jump host",
                _ => key,
            },
        }
    }

    /// The value as it is edited, or `None` when it is not set.
    fn text(self, target: &Target) -> Option<String> {
        match self {
            Self::Name => Some(target.name.clone()),
            Self::Host => target.host.clone(),
            Self::Port => target.port.map(|port| port.to_string()),
            Self::User => target.user.clone(),
            Self::DropAfter => target.drop_after.map(|seconds| seconds.to_string()),
            Self::Option(key) => target.options.first(key).map(str::to_owned),
        }
    }

    /// Set the value to `text`, or remove it when that is blank.
    fn set(self, target: &mut Target, text: &str) -> Result<(), String> {
        let word = text.trim();
        let checked = |check: fn(&str) -> Result<(), String>| {
            if word.is_empty() {
                return Ok(None);
            }
            check(word).map(|()| Some(word.to_owned()))
        };
        match self {
            Self::Name => {
                check_name(word)?;
                target.name = word.to_owned();
            }
            Self::Host => target.host = checked(check_host)?,
            Self::User => target.user = checked(check_user)?,
            Self::Port => {
                target.port = (!word.is_empty()).then(|| parse_port(word)).transpose()?;
            }
            Self::DropAfter => {
                target.drop_after = (!word.is_empty()).then(|| seconds(word)).transpose()?;
            }
            // Kept as typed; what blanks mean is for `ssh` to say.
            Self::Option(key) => {
                let value = (!word.is_empty()).then_some(text);
                target.options.set_first(key, value)?;
            }
        }
        Ok(())
    }
}

/// Read a drop time.
fn seconds(text: &str) -> Result<u64, String> {
    let scalar = Scalar::DropSilent;
    scalar.validate(text.parse().ok()).map_err(|_| {
        format!(
            "Enter a whole number from {} to {}",
            scalar.minimum(),
            crate::text::grouped(scalar.maximum())
        )
    })
}

/// A row that the cursor can be on.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Spot {
    /// `[ + ]` above the targets of ede.
    #[default]
    AddTarget,
    /// A target of ede, by its place in the list.
    Target(usize),
    /// A host of the ssh config, by its place in what was read.
    Host(usize),
    /// A value on a target's page.
    Field(Field),
    /// Opens the options without a row of their own.
    More,
    /// Opens the values in effect.
    Effect,
    /// Creates a target of ede for a host of the ssh config.
    Adopt,
    /// `[ + ]` above a list of options.
    AddOption,
    /// A value in a list of options.
    Option(Slot),
    /// The general drop time.
    Drop,
    /// One of the values in effect. Nothing happens on it; the cursor scrolls.
    Value(usize),
    /// Opens the list of all values in effect.
    All,
    /// How the login that Test started is going, or how it went. Opens a
    /// window with the whole text.
    Test,
    /// Wipes the password that ede remembers for the target.
    Forget,
}

impl Spot {
    /// Whether the row has a `[ - ]`.
    pub(crate) const fn removes(self) -> bool {
        matches!(self, Self::Target(_) | Self::Option(_))
    }

    /// Whether the row is only a `[ + ]`.
    pub(crate) const fn adds(self) -> bool {
        matches!(self, Self::AddTarget | Self::AddOption)
    }

    /// Whether the row leads to another page.
    pub(crate) const fn opens(self) -> bool {
        matches!(
            self,
            Self::Target(_) | Self::Host(_) | Self::More | Self::Effect | Self::All
        )
    }

    /// Whether the text of the row leaves room for a `[ + ]` or `[ - ]`.
    pub(crate) const fn is_indented(self) -> bool {
        self.removes() || self.adds() || matches!(self, Self::Host(_))
    }
}

/// One of the two fields in the row of an option.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Cell {
    /// The name of the option.
    Key,
    /// Its value.
    Value,
}

impl Cell {
    const fn other(self) -> Self {
        match self {
            Self::Key => Self::Value,
            Self::Value => Self::Key,
        }
    }
}

/// What the open field changes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Edit {
    /// The name of a target to add.
    NewTarget,
    /// A value on a target's page.
    Field(Field),
    /// An option to add. The field is this cell of its row.
    NewOption(Cell),
    /// The option at this place. The field is this cell of its row.
    Option(Slot, Cell),
    /// The general drop time.
    Drop,
}

impl Edit {
    /// The row with the field.
    const fn spot(self) -> Spot {
        match self {
            Self::NewTarget => Spot::AddTarget,
            Self::Field(field) => Spot::Field(field),
            Self::NewOption(_) => Spot::AddOption,
            Self::Option(slot, _) => Spot::Option(slot),
            Self::Drop => Spot::Drop,
        }
    }

    /// The cell of an option's row that the field is.
    pub(crate) const fn cell(self) -> Option<Cell> {
        match self {
            Self::NewOption(cell) | Self::Option(_, cell) => Some(cell),
            _ => None,
        }
    }
}

/// A line of an SSH page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Row {
    /// The heading of the rows below.
    Heading(String),
    /// An explanation, dim.
    Note(String),
    /// Something the user should know about their `ssh`.
    Problem(String),
    /// What is wrong with the row above.
    Error(String),
    /// A row for the cursor.
    Spot(Spot),
    /// The buttons for the field above, when its row has no room for them.
    Buttons,
    /// More of the text of [`Spot::Test`].
    Report(String),
}

/// The text of a row for the cursor.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Cells {
    /// The left column.
    pub label: String,
    /// The right column.
    pub value: String,
    /// The value is not one of the user's, but says that there is none.
    pub dim: bool,
    /// What can be entered, shown after the value where there is room.
    pub hint: String,
}

/// What a row shows beside or in place of its text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RowState {
    /// Nothing.
    Idle,
    /// A field, and the button that takes what was typed.
    Field(Edit, Button),
    /// The question whether to delete it.
    Confirm,
}

/// Below this width, a field's buttons are on a line of their own.
pub(crate) const WIDE: u16 = 70;

/// A text up to this width takes one line on every page.
const ONE_LINE: usize = 32;

/// The questions that are being answered on other threads.
#[derive(Debug, Default)]
struct Asked {
    computer: Option<Receiver<Computer>>,
    values: Option<(Receiver<Effect>, Stop)>,
}

/// What the SSH pages show of this computer.
#[derive(Debug)]
enum Computer {
    /// The hosts of the user's ssh config.
    Hosts(Vec<Host>),
    /// What is wrong with the `ssh` on it, if anything.
    Problem(Option<String>),
}

/// Ends the question that it belongs to when nobody waits for the answer.
#[derive(Debug, Default)]
struct Stop(Arc<AtomicBool>);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// What `ssh` answered about the values in effect, ready to be shown.
#[derive(Debug)]
enum Effect {
    /// The rows of the page, and all values by key.
    Values {
        shown: Vec<(&'static str, String)>,
        all: Vec<(String, String)>,
    },
    /// Why there are none.
    Failed(String),
}

/// The state of the SSH pages in a draft.
#[derive(Debug, Default)]
pub(super) struct Pane {
    view: View,
    cursor: Spot,
    /// The cursor is on the `[ - ]` of its row.
    removing: bool,
    /// The text of the other cell while one cell of an option is edited.
    other: String,
    /// Whether this session can change settings.
    pub(super) writable: bool,
    hosts: Vec<Host>,
    /// The hosts were read at least once.
    read: bool,
    problem: Option<String>,
    /// What is shown of this computer has to be asked again.
    stale: bool,
    effect: Option<Effect>,
    asked: Asked,
    /// What `ssh` refused in the last save, until the user changes something.
    pub(super) refusal: Option<Refusal>,
    /// The login that Test started on this page.
    test: Option<Test>,
    /// ede remembers a password for the target of this page.
    remembers: bool,
}

impl Pane {
    /// The first page, with nothing known yet.
    pub(super) fn new() -> Self {
        Self {
            stale: true,
            ..Self::default()
        }
    }

    fn open(&mut self, view: View, cursor: Spot) {
        if view.of() != self.view.of() || !view.asks() {
            self.effect = None;
            self.asked.values = None;
        }
        // A test ends with its page.
        self.test = None;
        self.remembers = false;
        self.view = view;
        self.cursor = cursor;
        self.removing = false;
    }

    /// Take in what arrived, and ask what is not known. Whether anything new
    /// is to be shown.
    fn poll(&mut self, ssh: Option<&Ssh>, revision: &Revision) -> bool {
        let mut changed = false;
        while let Some(computer) = &self.asked.computer {
            match computer.try_recv() {
                Ok(Computer::Hosts(hosts)) => {
                    changed |= !self.read || self.hosts != hosts;
                    self.take_hosts(hosts);
                }
                Ok(Computer::Problem(problem)) => {
                    changed |= self.problem != problem;
                    self.problem = problem;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => self.asked.computer = None,
            }
        }
        if let Some((values, _)) = &self.asked.values {
            let effect = match values.try_recv() {
                Err(TryRecvError::Empty) => None,
                answer => Some(answer.unwrap_or_else(|_| Effect::not_asked())),
            };
            if effect.is_some() {
                self.asked.values = None;
                self.effect = effect;
                changed = true;
            }
        }
        let Some(ssh) = ssh else {
            changed |= std::mem::take(&mut self.stale);
            self.read = true;
            return changed;
        };
        let owner = self.owner(revision);
        let remembers = owner.is_some_and(|owner| ssh.vault().remembers(&owner));
        changed |= self.remembers != remembers;
        self.remembers = remembers;
        if self.stale && self.asked.computer.is_none() {
            self.stale = false;
            let ssh = ssh.clone();
            let (sender, receiver) = channel();
            let ask = move || {
                let _ = sender.send(Computer::Hosts(ssh.hosts()));
                let _ = sender.send(Computer::Problem(ssh.found().advice()));
            };
            if spawn(ask) {
                self.asked.computer = Some(receiver);
            }
        }
        if self.view.asks()
            && self.effect.is_none()
            && self.asked.values.is_none()
            && let Some(name) = self.view.of().and_then(|of| self.name(of, revision))
        {
            let (ssh, name, config) = (ssh.clone(), name.to_owned(), revision.ssh_config());
            let (sender, receiver) = channel();
            let stop = Stop::default();
            let stopped = stop.0.clone();
            let ask = move || {
                let answer = ssh.ask(&name, &config, &|| stopped.load(Ordering::Acquire));
                let _ = sender.send(Effect::new(answer, &config));
            };
            if spawn(ask) {
                self.asked.values = Some((receiver, stop));
            } else {
                self.effect = Some(Effect::not_asked());
                changed = true;
            }
        }
        changed
    }

    /// Show new hosts. A page about one stays with it.
    fn take_hosts(&mut self, hosts: Vec<Host>) {
        let place = |index: usize| {
            let name = &self.hosts.get(index)?.name;
            hosts.iter().position(|host| host.name == *name)
        };
        let moved = match self.view {
            View::Host(index) => place(index).map(View::Host),
            View::Effect(Of::Host(index)) => place(index).map(|at| View::Effect(Of::Host(at))),
            View::All(Of::Host(index)) => place(index).map(|at| View::All(Of::Host(at))),
            view => Some(view),
        };
        let cursor = match self.cursor {
            Spot::Host(index) => place(index).map_or(Spot::AddTarget, Spot::Host),
            cursor => cursor,
        };
        self.hosts = hosts;
        self.read = true;
        match moved {
            Some(view) => {
                self.view = view;
                self.cursor = cursor;
            }
            None => self.open(View::Targets, Spot::AddTarget),
        }
    }

    /// The target of the page, when it has the Test button.
    fn owner(&self, revision: &Revision) -> Option<Owner> {
        let of = self.view.of().filter(|_| self.view.tests())?;
        Some(Owner {
            name: self.name(of, revision)?.to_owned(),
            is_target: matches!(of, Of::Target(_)),
        })
    }

    fn name<'a>(&'a self, of: Of, revision: &'a Revision) -> Option<&'a str> {
        match of {
            Of::Target(index) => revision.ssh.targets.get(index).map(|target| &*target.name),
            Of::Host(index) => self.hosts.get(index).map(|host| &*host.name),
        }
    }
}

/// The address of a target, and whether the ssh config has a host of its name.
pub(crate) fn target_text(target: &Target, hosts: &[Host]) -> String {
    let mut text = target.address();
    if hosts.iter().any(|host| host.name == target.name) {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str("· also in ssh config");
    }
    text
}

/// The options on the page `view`: the Global ones, or those of its target.
fn options_of(revision: &Revision, view: View) -> Option<&Options> {
    match view {
        View::Global => Some(&revision.ssh.options),
        view => match view.of()? {
            Of::Target(index) => Some(&revision.ssh.targets.get(index)?.options),
            Of::Host(_) => None,
        },
    }
}

/// Run `ask` on a thread of its own. Nothing waits for it, also not at the end
/// of ede.
fn spawn(ask: impl FnOnce() + Send + 'static) -> bool {
    let thread = thread::Builder::new().name("ede-ssh-settings".into());
    thread.spawn(ask).is_ok()
}

impl Effect {
    /// No thread could be started to ask, or it ended early.
    fn not_asked() -> Self {
        Self::Failed("ssh could not be asked".into())
    }

    fn new(answer: Answer, config: &Config) -> Self {
        let values = match answer {
            Answer::Values(values) => values,
            Answer::Refused(refusal) => return Self::Failed(describe_refusal(&refusal, config)),
            Answer::Late => return Self::Failed(NO_ANSWER.into()),
            Answer::Unavailable(reason) => return Self::Failed(reason),
        };
        let shown = summary(&values);
        let mut all = values;
        // The values of one key keep the order that `ssh` uses them in.
        all.sort_by_key(|(key, _)| key.to_ascii_lowercase());
        Self::Values { shown, all }
    }
}

/// The rows of the page for the values in effect, from the lines of `ssh -G`.
fn summary(values: &[(String, String)]) -> Vec<(&'static str, String)> {
    let all = |key: &str| {
        let values = values.iter().filter(|(other, _)| same_key(key, other));
        let values: Vec<_> = values.map(|(_, value)| value.as_str()).collect();
        values.join(", ")
    };
    // `ssh -G` prints two words of its own for what is written as yes and no.
    let answer = |key: &str| match &*all(key) {
        "true" => "yes".to_owned(),
        "false" => "no".to_owned(),
        "" => "none".to_owned(),
        value => value.to_owned(),
    };
    let number = |key: &str| all(key).parse::<u64>().unwrap_or(0);
    let (interval, count) = (number("ServerAliveInterval"), number("ServerAliveCountMax"));
    let drop = match (interval, count) {
        (0, _) => "never (ServerAliveInterval 0)".to_owned(),
        (_, 0) => "never (ServerAliveCountMax 0)".to_owned(),
        _ => format!(
            "{} s (ServerAliveInterval {interval} × {count})",
            crate::text::grouped(interval.saturating_mul(count))
        ),
    };
    let mut rows = vec![
        ("Host", answer("HostName")),
        ("Port", answer("Port")),
        ("User", answer("User")),
        ("Key files", answer(KEY_FILE)),
        ("Jump host", answer(JUMP_HOST)),
    ];
    for key in [
        "UserKnownHostsFile",
        "StrictHostKeyChecking",
        "Ciphers",
        "KexAlgorithms",
        "HostKeyAlgorithms",
        "MACs",
        "PubkeyAcceptedAlgorithms",
    ] {
        rows.push((key, answer(key)));
    }
    rows.push(("Drop a silent connection after", drop));
    rows
}

/// Break `text` into lines of at most `width` cells, between words where
/// possible.
fn wrap(text: &str, width: u16) -> Vec<String> {
    let width = usize::from(width.max(2));
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let line = lines.last_mut().expect("a line");
        if !line.is_empty() && line.width() + 1 + word.width() <= width {
            line.push(' ');
            line.push_str(word);
            continue;
        }
        if !line.is_empty() {
            lines.push(String::new());
        }
        for grapheme in word.graphemes(true) {
            let line = lines.last_mut().expect("a line");
            if line.width() + grapheme.width() > width {
                lines.push(grapheme.to_owned());
            } else {
                line.push_str(grapheme);
            }
        }
    }
    lines
}

/// Whether the option at `slot` is in the list of its page, and not in a row of
/// its own on the target's page.
fn is_listed(scope: Scope, slot: Slot, key: &str) -> bool {
    scope == Scope::Global || slot.value > 0 || own_row(key).is_none()
}

impl Draft {
    /// The SSH page that the selected row stands for.
    pub(super) fn ssh_page(&self) -> Option<SshPage> {
        super::General::at(self.selected).and_then(super::General::ssh_page)
    }

    /// Whether an SSH page is shown.
    pub(crate) fn ssh_shown(&self) -> bool {
        self.ssh_page().is_some() && self.show_sections()
    }

    /// Whether the SSH page that is shown was opened from another one.
    pub(crate) fn ssh_deep(&self) -> bool {
        self.ssh_shown() && self.ssh.view.parent().is_some()
    }

    /// Select the row at `index`. An SSH page is shown from its start.
    pub(super) fn select(&mut self, index: usize) {
        self.selected = index;
        self.chord = 0;
        self.ssh.test = None;
        if let Some(page) = self.ssh_page() {
            self.open_ssh(page.view());
        }
    }

    /// Show `view` with the cursor on its first row.
    fn open_ssh(&mut self, view: View) {
        self.ssh.open(view, Spot::default());
        let first = self.ssh_spots().first().copied();
        self.ssh.cursor = first.unwrap_or_default();
        self.generation = self.generation.wrapping_add(1);
    }

    /// Leave a page for the one it was opened from. `false` when there is none.
    pub(super) fn leave_ssh(&mut self) -> bool {
        let Some((view, cursor)) = self.ssh.view.parent().filter(|_| self.ssh_shown()) else {
            return false;
        };
        self.ssh.open(view, cursor);
        self.settle_ssh(0);
        true
    }

    /// Keep the cursor on a row of the page. `index` is where it was.
    fn settle_ssh(&mut self, index: usize) {
        let spots = self.ssh_spots();
        if !spots.contains(&self.ssh.cursor) {
            let last = spots.len().saturating_sub(1);
            self.ssh.cursor = spots.get(index.min(last)).copied().unwrap_or_default();
            self.ssh.removing = false;
        }
        self.generation = self.generation.wrapping_add(1);
    }

    /// Carry the SSH pages over to the settings that were just loaded, saved or
    /// discarded. `before` holds the settings that were shown until now.
    pub(super) fn renew_ssh(&mut self, mut pane: Pane, before: &Revision) {
        let place = |index: usize| {
            let name = &before.ssh.targets.get(index)?.name;
            self.revision.ssh.find(name)
        };
        let view = match pane.view {
            View::Target(index) => place(index).map(View::Target),
            View::More(index) => place(index).map(View::More),
            View::Effect(Of::Target(index)) => place(index).map(|at| View::Effect(Of::Target(at))),
            View::All(Of::Target(index)) => place(index).map(|at| View::All(Of::Target(at))),
            view => Some(view),
        };
        // The cursor stays on its target or option too.
        let cursor = match pane.cursor {
            Spot::Target(index) => place(index).map(Spot::Target),
            Spot::Option(slot) => view.and_then(|view| {
                let value = options_of(before, pane.view)?.at(slot)?;
                let mut values = options_of(&self.revision, view)?.values();
                let same = values.find(|(_, key, text)| (*key, *text) == value);
                same.map(|(slot, ..)| Spot::Option(slot))
            }),
            _ => None,
        };
        pane.cursor = cursor.unwrap_or(pane.cursor);
        // The values in effect are asked for again.
        pane.effect = None;
        pane.asked.values = None;
        pane.refusal = None;
        pane.stale = true;
        if view.is_none() {
            // The page is gone.
            pane.test = None;
        }
        pane.view = view.unwrap_or_default();
        self.ssh = pane;
        self.settle_ssh(0);
    }

    fn target(&self) -> Option<(usize, &Target)> {
        match self.ssh.view.of()? {
            Of::Target(index) => Some((index, self.revision.ssh.targets.get(index)?)),
            Of::Host(_) => None,
        }
    }

    /// The options on the page: the Global ones, or those of the target.
    fn ssh_options(&self) -> (Scope, Option<&Options>) {
        let scope = match self.ssh.view {
            View::Global => Scope::Global,
            _ => Scope::Target,
        };
        (scope, options_of(&self.revision, self.ssh.view))
    }

    /// The values in the list of options, without those that have a row of
    /// their own.
    fn listed_options(&self) -> impl Iterator<Item = Slot> {
        let (scope, options) = self.ssh_options();
        options
            .into_iter()
            .flat_map(Options::values)
            .filter(move |(slot, key, _)| is_listed(scope, *slot, key))
            .map(|(slot, ..)| slot)
    }

    /// The hosts of the ssh config that ede has no target for. Names are
    /// compared as `ssh` does it, by their exact letters.
    fn listed_hosts(&self) -> impl Iterator<Item = usize> {
        let targets = &self.revision.ssh.targets;
        self.ssh
            .hosts
            .iter()
            .enumerate()
            .filter(|(_, host)| !targets.iter().any(|target| target.name == host.name))
            .map(|(index, _)| index)
    }

    /// The rows for the cursor, in order.
    pub(super) fn ssh_spots(&self) -> Vec<Spot> {
        let rows = self.ssh_content();
        rows.into_iter()
            .filter_map(|row| match row {
                Row::Spot(spot) => Some(spot),
                _ => None,
            })
            .collect()
    }

    /// What decides where the rows of the page are and what a click on them
    /// is about: the rows, the names of the hosts, the texts that can need
    /// more than one line, and the cursor.
    fn ssh_places(&self) -> (Vec<(Option<Spot>, String)>, Spot) {
        let rows = self.ssh_content().into_iter();
        let places = rows.map(|row| match row {
            Row::Spot(spot @ Spot::Host(index)) => {
                let name = self.ssh.name(Of::Host(index), &self.revision);
                (Some(spot), name.unwrap_or_default().to_owned())
            }
            Row::Spot(Spot::Test) => (Some(Spot::Test), self.ssh_test_lines(u16::MAX).join("\n")),
            Row::Spot(spot) => (Some(spot), String::new()),
            Row::Heading(text) | Row::Note(text) | Row::Problem(text) | Row::Error(text)
                if text.width() > ONE_LINE =>
            {
                (None, text)
            }
            _ => (None, String::new()),
        });
        (places.collect(), self.ssh.cursor)
    }

    /// The page without what depends on the width or on an open field.
    fn ssh_content(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        rows.extend(self.ssh.test.is_some().then_some(Row::Spot(Spot::Test)));
        rows.extend(self.ssh.problem.clone().map(Row::Problem));
        rows.extend(self.ssh.remembers.then_some(Row::Spot(Spot::Forget)));
        let heading = |text: &str| Row::Heading(text.to_owned());
        let note = |text: &str| Row::Note(text.to_owned());
        match self.ssh.view {
            View::Targets => {
                rows.push(heading("Targets stored by ede"));
                if self.ssh.writable {
                    rows.push(Row::Spot(Spot::AddTarget));
                }
                let targets = 0..self.revision.ssh.targets.len();
                rows.extend(targets.map(|index| Row::Spot(Spot::Target(index))));
                rows.push(heading("Hosts from your ssh config"));
                let hosts = self
                    .listed_hosts()
                    .map(|index| Row::Spot(Spot::Host(index)));
                rows.extend(hosts);
                if !self.ssh.read {
                    rows.push(note("Reading ~/.ssh/config…"));
                } else if self.ssh.hosts.is_empty() {
                    rows.push(note("No hosts found in ~/.ssh/config"));
                }
            }
            View::Target(_) => {
                for (title, fields) in FIELDS {
                    rows.push(heading(title));
                    rows.extend(fields.iter().map(|field| Row::Spot(Spot::Field(*field))));
                }
                rows.push(heading("Other"));
                rows.extend([Row::Spot(Spot::More), Row::Spot(Spot::Effect)]);
            }
            View::Host(_) => {
                rows.push(note("From your ssh config. ede does not change that file."));
                rows.push(Row::Spot(Spot::Effect));
                if self.ssh.writable {
                    rows.push(Row::Spot(Spot::Adopt));
                }
            }
            View::More(_) | View::Global => {
                if self.ssh.view == View::Global {
                    rows.push(note(
                        "Used for every SSH connection unless the target or your ssh config \
                         sets the option",
                    ));
                }
                if self.ssh.writable {
                    rows.push(Row::Spot(Spot::AddOption));
                }
                let options = self
                    .listed_options()
                    .map(|slot| Row::Spot(Spot::Option(slot)));
                rows.extend(options);
                if !self.ssh.writable && self.listed_options().next().is_none() {
                    rows.push(note("No options"));
                }
            }
            View::Connection => rows.extend([
                heading("Dropped connections"),
                Row::Spot(Spot::Drop),
                note(
                    "ede asks the server for a sign of life and drops the connection when \
                     none arrives in this time. Your ssh config and a target's own value \
                     come first.",
                ),
                note("Applies at the next login to each server."),
            ]),
            View::Effect(of) | View::All(of) => {
                let name = self.ssh.name(of, &self.revision).unwrap_or_default();
                rows.push(Row::Heading(format!("What ssh will use for {name}")));
                match &self.ssh.effect {
                    None => rows.push(note("Asking ssh…")),
                    Some(Effect::Failed(reason)) => {
                        rows.push(Row::Error(crate::text::safe(reason)));
                    }
                    Some(Effect::Values { shown, all }) => {
                        let is_all = matches!(self.ssh.view, View::All(_));
                        let count = if is_all { all.len() } else { shown.len() };
                        rows.extend((0..count).map(|index| Row::Spot(Spot::Value(index))));
                        rows.extend((!is_all).then_some(Row::Spot(Spot::All)));
                    }
                }
            }
        }
        rows
    }

    /// The lines of the page at this width.
    pub(crate) fn ssh_rows(&self, width: u16) -> Vec<Row> {
        let mut rows = Vec::new();
        for row in self.ssh_content() {
            let wrapped = |text: &str, kind: fn(String) -> Row| {
                // Texts are indented as the rows are.
                let lines = wrap(text, width.saturating_sub(1));
                lines.into_iter().map(kind).collect::<Vec<_>>()
            };
            match row {
                Row::Note(text) => rows.extend(wrapped(&text, Row::Note)),
                Row::Problem(text) => rows.extend(wrapped(&text, Row::Problem)),
                Row::Error(text) => rows.extend(wrapped(&text, Row::Error)),
                Row::Spot(Spot::Test) => {
                    rows.push(Row::Spot(Spot::Test));
                    let lines = self.ssh_test_lines(width).into_iter();
                    rows.extend(lines.skip(1).map(Row::Report));
                }
                Row::Spot(spot) => {
                    rows.push(Row::Spot(spot));
                    if matches!(self.ssh_row_state(spot), RowState::Field(..)) && width < WIDE {
                        rows.push(Row::Buttons);
                    }
                    if let Some(text) = self.row_error(spot) {
                        rows.extend(wrapped(&crate::text::safe(text), Row::Error));
                    }
                }
                row => rows.push(row),
            }
        }
        rows
    }

    /// What Test has to say, in lines of at most `width` cells with the blank
    /// before each. The words of `ssh` are indented.
    pub(crate) fn ssh_test_lines(&self, width: u16) -> Vec<String> {
        let lines = self.ssh.test.iter().flat_map(Test::lines);
        lines
            .flat_map(|line| {
                let line = crate::text::safe(&line);
                let text = line.trim_start();
                let indent = line.len() - text.len();
                let width = width.saturating_sub(1 + indent as u16);
                let wrapped = wrap(text, width).into_iter();
                wrapped.map(move |line| format!("{:indent$}{line}", ""))
            })
            .collect()
    }

    /// Whether Test did not get in.
    pub(crate) fn ssh_test_failed(&self) -> bool {
        self.ssh.test.as_ref().is_some_and(Test::is_failure)
    }

    /// The button that starts or stops a test, on the pages that have it.
    pub(super) fn ssh_test_button(&self) -> Option<Button> {
        let is_running = self.ssh.test.as_ref().is_some_and(Test::is_running);
        let button = if is_running {
            Button::StopTest
        } else {
            Button::Test
        };
        (self.ssh_shown() && self.ssh.view.tests()).then_some(button)
    }

    /// The first line that is shown of `rows` when `height` lines fit, so that
    /// the row with the cursor is visible with all that belongs to it.
    pub(crate) fn ssh_start(&self, rows: &[Row], height: u16) -> usize {
        let cursor = Row::Spot(self.ssh.cursor);
        let at = rows.iter().position(|row| *row == cursor).unwrap_or(0);
        let after = rows.get(at + 1..).unwrap_or_default();
        let more = if after.iter().any(|row| matches!(row, Row::Spot(_))) {
            let belongs = |row: &&Row| matches!(row, Row::Buttons | Row::Error(_) | Row::Report(_));
            after.iter().take_while(belongs).count()
        } else {
            // The cursor cannot go further down.
            after.len()
        };
        (at + more + 1).saturating_sub(usize::from(height)).min(at)
    }

    /// What is wrong with the text in the open field.
    pub(crate) fn ssh_error(&self) -> Option<&str> {
        let open = matches!(self.page, Page::Edit(Operation::Ssh(_)));
        self.feedback.as_deref().filter(|_| open)
    }

    /// What is wrong with a row: with what was just typed there, or with what
    /// `ssh` refused.
    fn row_error(&self, spot: Spot) -> Option<&str> {
        if let Page::Edit(Operation::Ssh(edit)) = self.page
            && edit.spot() == spot
        {
            return self.ssh_error();
        }
        let refusal = self.ssh.refusal.as_ref()?;
        let refused = self.refused_row(refusal.origin.as_ref()?)?;
        (refused == spot).then_some(&*refusal.text)
    }

    /// The row of the page that `origin` is about.
    fn refused_row(&self, origin: &Origin) -> Option<Spot> {
        let named = |index: usize| {
            let target = self.revision.ssh.targets.get(index);
            target.is_some_and(|target| Some(&target.name) == origin.target.as_ref())
        };
        match self.ssh.view {
            View::Targets => (0..self.revision.ssh.targets.len())
                .find(|index| named(*index))
                .map(Spot::Target),
            View::Target(index) | View::More(index) if named(index) => {
                let target = &self.revision.ssh.targets[index];
                let row = match origin.part {
                    Part::Whole => Spot::Field(Field::Name),
                    Part::Host => Spot::Field(Field::Host),
                    Part::Port => Spot::Field(Field::Port),
                    Part::User => Spot::Field(Field::User),
                    Part::DropAfter => Spot::Field(Field::DropAfter),
                    Part::Option(slot) => {
                        let (key, _) = target.options.at(slot)?;
                        match own_row(key).filter(|_| slot.value == 0) {
                            Some(field) => Spot::Field(field),
                            None if matches!(self.ssh.view, View::More(_)) => Spot::Option(slot),
                            None => Spot::More,
                        }
                    }
                };
                Some(row)
            }
            View::Global if origin.target.is_none() => match origin.part {
                Part::Option(slot) => Some(Spot::Option(slot)),
                _ => None,
            },
            View::Connection if origin.target.is_none() => {
                (origin.part == Part::DropAfter).then_some(Spot::Drop)
            }
            _ => None,
        }
    }

    /// Show what `ssh` refused: the page with the row that it is about.
    pub(super) fn show_refusal(&mut self, refusal: Option<Refusal>) {
        self.ssh.refusal = refusal;
        let Some(origin) = (self.ssh.refusal.as_ref()).and_then(|refusal| refusal.origin.clone())
        else {
            return;
        };
        let targets = &self.revision.ssh.targets;
        let views = match &origin.target {
            Some(name) => {
                let Some(index) = targets.iter().position(|target| target.name == *name) else {
                    return;
                };
                [View::Target(index), View::More(index)]
            }
            None => [View::Connection, View::Global],
        };
        let page = match views[0] {
            View::Connection if origin.part == Part::DropAfter => SshPage::Connection,
            View::Connection => SshPage::Options,
            _ => SshPage::Targets,
        };
        self.select(self.group_start(Group::Ssh(page)));
        for view in views {
            self.ssh.open(view, Spot::default());
            match self.refused_row(&origin) {
                Some(spot) if spot != Spot::More => {
                    self.ssh.cursor = spot;
                    break;
                }
                _ => {}
            }
        }
        self.settle_ssh(0);
    }

    /// The names of the pages above the one that is shown, and its own.
    pub(super) fn ssh_breadcrumb(&self) -> Option<String> {
        let page = self.ssh_page()?;
        let mut names = Vec::new();
        let mut view = Some(self.ssh.view);
        while let Some(shown) = view {
            names.push(match shown {
                View::Targets | View::Global | View::Connection => page.label(),
                View::Target(_) | View::Host(_) => shown
                    .of()
                    .and_then(|of| self.ssh.name(of, &self.revision))
                    .unwrap_or_default(),
                View::More(_) => "More options",
                View::Effect(_) => "Values in effect",
                View::All(_) => "All values",
            });
            view = shown.parent().map(|(view, _)| view);
        }
        names.reverse();
        Some(names.join(" › "))
    }

    /// The row with the cursor.
    pub(crate) fn ssh_cursor(&self) -> Spot {
        self.ssh.cursor
    }

    /// Whether the settings can be changed.
    pub(crate) fn ssh_writable(&self) -> bool {
        self.ssh.writable
    }

    pub(super) fn ssh_focus(&self) -> Control {
        let cursor = self.ssh.cursor;
        if !self.ssh_spots().contains(&cursor) {
            return if self.ssh_deep() {
                Control::SettingsButton(Button::Back)
            } else {
                self.section_focus()
            };
        }
        if self.ssh.removing {
            Control::SettingsSshRemove(cursor)
        } else {
            Control::SettingsSsh(cursor)
        }
    }

    pub(super) fn move_ssh(&mut self, delta: isize) {
        let spots = self.ssh_spots();
        let at = spots.iter().position(|spot| *spot == self.ssh.cursor);
        let next = at.unwrap_or(0).saturating_add_signed(delta);
        if let Some(spot) = spots.get(next.min(spots.len().saturating_sub(1))) {
            self.ssh.cursor = *spot;
            self.ssh.removing &= spot.removes();
        }
        self.generation = self.generation.wrapping_add(1);
    }

    /// What `spot` shows besides its text.
    pub(crate) fn ssh_row_state(&self, spot: Spot) -> RowState {
        match self.page {
            Page::Edit(Operation::Ssh(edit)) if edit.spot() == spot => {
                let button = match edit {
                    Edit::NewTarget | Edit::NewOption(_) => Button::RowAdd,
                    _ => Button::RowSave,
                };
                RowState::Field(edit, button)
            }
            Page::SshDelete(deleted) if deleted == spot => RowState::Confirm,
            _ => RowState::Idle,
        }
    }

    /// The text of the option cell that is not being edited.
    pub(crate) fn ssh_other_cell(&self) -> &str {
        &self.ssh.other
    }

    /// The text of a row.
    pub(crate) fn ssh_cells(&self, spot: Spot) -> Cells {
        let set = |label: &str, value: &str| Cells {
            label: crate::text::safe(label),
            value: crate::text::safe(value),
            ..Cells::default()
        };
        let unset = |label: &str, value: &str| Cells {
            dim: true,
            ..set(label, value)
        };
        match spot {
            Spot::AddTarget | Spot::AddOption => Cells::default(),
            Spot::Target(index) => {
                let Some(target) = self.revision.ssh.targets.get(index) else {
                    return Cells::default();
                };
                set(&target.name, &target_text(target, &self.ssh.hosts))
            }
            Spot::Host(index) => match self.ssh.hosts.get(index) {
                Some(host) => set(&host.name, &host.address()),
                None => Cells::default(),
            },
            Spot::Field(field) => {
                let value = self.target().and_then(|(_, target)| field.text(target));
                match (value, field) {
                    (Some(value), _) => set(field.label(), &value),
                    (None, Field::Port) => unset(field.label(), "22 (default)"),
                    (None, _) => unset(field.label(), "(not set)"),
                }
            }
            Spot::More => {
                let label = format!("More options ({}) ›", self.listed_options().count());
                set(&label, "")
            }
            Spot::Effect => set("Values in effect ›", ""),
            Spot::Adopt => set("Add ede options for this host", ""),
            Spot::Forget => set("Forget", ""),
            // Its text depends on the width.
            Spot::Test => Cells::default(),
            Spot::Option(slot) => match self.ssh_options().1.and_then(|options| options.at(slot)) {
                Some((key, value)) => set(key, value),
                None => Cells::default(),
            },
            Spot::Drop => {
                let scalar = Scalar::DropSilent;
                let value = self.revision.values.override_value(scalar);
                let shown = crate::text::grouped(value.unwrap_or(scalar.default()));
                let source = if value.is_some() { "" } else { " (default)" };
                let most = crate::text::grouped(scalar.maximum());
                Cells {
                    hint: format!("{}–{most}", scalar.minimum()),
                    ..set(scalar.label(), &format!("{shown}{source}"))
                }
            }
            Spot::Value(index) => match (&self.ssh.effect, self.ssh.view) {
                (Some(Effect::Values { all, .. }), View::All(_)) => all
                    .get(index)
                    .map_or_else(Cells::default, |(key, value)| set(key, value)),
                (Some(Effect::Values { shown, .. }), _) => shown
                    .get(index)
                    .map_or_else(Cells::default, |(key, value)| set(key, value)),
                _ => Cells::default(),
            },
            Spot::All => {
                let count = match &self.ssh.effect {
                    Some(Effect::Values { all, .. }) => all.len(),
                    _ => 0,
                };
                set(&format!("All values ({count}) ›"), "")
            }
        }
    }

    /// The width that the left column of the page needs, with the gap after it.
    pub(crate) fn ssh_column(&self) -> u16 {
        let longest = |names: &mut dyn Iterator<Item = &str>| {
            names.map(UnicodeWidthStr::width).max().unwrap_or(0) as u16 + 2
        };
        match self.ssh.view {
            View::Targets => {
                let targets = self.revision.ssh.targets.iter().map(|target| &*target.name);
                let hosts = self.ssh.hosts.iter().map(|host| &*host.name);
                longest(&mut targets.chain(hosts)).max(14)
            }
            View::More(_) | View::Global => {
                let options = self.ssh_options().1.into_iter().flat_map(Options::settings);
                longest(&mut options.map(|setting| &*setting.key)).max(26)
            }
            View::All(_) => match &self.ssh.effect {
                Some(Effect::Values { all, .. }) => {
                    longest(&mut all.iter().map(|(key, _)| &**key)).max(26)
                }
                _ => 26,
            },
            _ => 26,
        }
    }

    /// Whether what is typed in the open field differs from what is stored.
    pub(super) fn ssh_field_dirty(&self, edit: Edit) -> bool {
        let field = &self.field;
        match edit {
            Edit::NewTarget => !field.trim().is_empty(),
            Edit::Field(row) => {
                let value = self.target().and_then(|(_, target)| row.text(target));
                value.unwrap_or_default() != *field
            }
            Edit::NewOption(_) => !field.trim().is_empty() || !self.ssh.other.trim().is_empty(),
            Edit::Option(slot, cell) => {
                self.ssh_options().1.and_then(|options| options.at(slot)) != Some(self.typed(cell))
            }
            Edit::Drop => *field != self.revision.values.get(Scalar::DropSilent).to_string(),
        }
    }

    /// The key and the value as typed, when the field is `cell`.
    fn typed(&self, cell: Cell) -> (&str, &str) {
        match cell {
            Cell::Key => (&self.field, &self.ssh.other),
            Cell::Value => (&self.ssh.other, &self.field),
        }
    }

    /// Edit the other cell of the option's row.
    pub(super) fn swap_ssh_cells(&mut self) -> bool {
        let Page::Edit(Operation::Ssh(edit)) = self.page else {
            return false;
        };
        let edit = match edit {
            Edit::NewOption(cell) => Edit::NewOption(cell.other()),
            Edit::Option(slot, cell) => Edit::Option(slot, cell.other()),
            _ => return false,
        };
        std::mem::swap(&mut self.field, &mut self.ssh.other);
        self.page = Page::Edit(Operation::Ssh(edit));
        self.generation = self.generation.wrapping_add(1);
        true
    }

    /// After the key of an option was typed, its value is still missing. The
    /// next thing to do is to type that.
    pub(super) fn ssh_wants_value(&self) -> bool {
        let Page::Edit(Operation::Ssh(Edit::NewOption(Cell::Key))) = self.page else {
            return false;
        };
        self.ssh.other.trim().is_empty()
            && check_key(self.field.trim(), self.ssh_options().0).is_ok()
    }

    /// Put what was typed into the draft.
    pub(super) fn accept_ssh(&mut self, edit: Edit) -> Result<(), String> {
        let mut note = None;
        let before = self.revision.ssh.clone();
        match edit {
            Edit::NewTarget => {
                let name = self.field.trim().to_owned();
                if !name.is_empty() {
                    self.add_target(&name)?;
                }
            }
            Edit::Field(row) => {
                let Some((index, target)) = self.target() else {
                    return Err("That target was removed".into());
                };
                let mut target = target.clone();
                row.set(&mut target, &self.field)?;
                let other = self.revision.ssh.find(&target.name);
                if other.is_some_and(|other| other != index) {
                    return Err(self.already_listed(&target.name));
                }
                self.revision.ssh.targets[index] = target;
            }
            Edit::NewOption(cell) | Edit::Option(_, cell) => {
                let (scope, options) = self.ssh_options();
                let mut options = options.ok_or("That target was removed")?.clone();
                let (key, value) = self.typed(cell);
                let (key, value) = (key.trim().to_owned(), value.to_owned());
                let slot = match edit {
                    Edit::Option(slot, _) => Some(options.replace(slot, &key, &value, scope)?),
                    _ if key.is_empty() && value.trim().is_empty() => None,
                    _ => Some(options.add(&key, &value, scope)?),
                };
                if let Some(slot) = slot {
                    self.ssh.cursor = Spot::Option(slot);
                    if !is_listed(scope, slot, &key)
                        && let Some(row) = own_row(&key)
                    {
                        let row = row.label();
                        note = Some(format!("{row} has a row of its own on the target's page"));
                        self.ssh.cursor = Spot::AddOption;
                    }
                }
                match self.ssh.view.of() {
                    Some(Of::Target(index)) => self.revision.ssh.targets[index].options = options,
                    _ => self.revision.ssh.options = options,
                }
            }
            Edit::Drop => {
                let value = seconds(self.field.trim())?;
                if value != self.revision.values.get(Scalar::DropSilent) {
                    self.revision.values.set(Scalar::DropSilent, Some(value));
                    self.ssh.refusal = None;
                }
            }
        }
        if self.revision.ssh != before {
            self.ssh.refusal = None;
        }
        self.feedback = note;
        self.field.clear();
        self.ssh.other.clear();
        self.generation = self.generation.wrapping_add(1);
        Ok(())
    }

    /// **Restore Defaults** left only the targets of the SSH settings.
    pub(super) fn restored_ssh(&mut self) {
        self.ssh.refusal = None;
        if self.feedback.is_none() && !self.revision.ssh.targets.is_empty() {
            self.feedback = Some("Targets stored by ede are kept.".into());
        }
        self.settle_ssh(0);
    }

    fn already_listed(&self, name: &str) -> String {
        let other = self.revision.ssh.find(name);
        let other = other.map_or(name, |index| &self.revision.ssh.targets[index].name);
        format!("{other} is already listed")
    }

    /// Add a target of this name and show its page.
    fn add_target(&mut self, name: &str) -> Result<(), String> {
        check_name(name)?;
        if self.revision.ssh.find(name).is_some() {
            return Err(self.already_listed(name));
        }
        if self.revision.ssh.targets.len() >= TARGETS {
            return Err(format!("At most {TARGETS} targets"));
        }
        self.revision.ssh.targets.push(Target {
            name: name.to_owned(),
            ..Target::default()
        });
        self.ssh.refusal = None;
        let index = self.revision.ssh.targets.len() - 1;
        self.ssh.open(View::Target(index), Spot::Field(Field::Host));
        Ok(())
    }

    /// Delete the target or the option at `spot`.
    pub(super) fn delete_ssh(&mut self, spot: Spot) {
        let spots = self.ssh_spots();
        let index = spots.iter().position(|other| *other == spot).unwrap_or(0);
        match (spot, self.ssh.view.of()) {
            (Spot::Target(index), _) if index < self.revision.ssh.targets.len() => {
                self.revision.ssh.targets.remove(index);
            }
            (Spot::Option(slot), Some(Of::Target(index))) => {
                if let Some(target) = self.revision.ssh.targets.get_mut(index) {
                    target.options.remove(slot);
                }
            }
            (Spot::Option(slot), None) => self.revision.ssh.options.remove(slot),
            _ => return,
        }
        self.ssh.refusal = None;
        // The row that took its place, or the one before at the end of a list.
        let spots = self.ssh_spots();
        let next = spots.get(index).filter(|next| next.removes());
        let next = next.or_else(|| spots.get(index.saturating_sub(1)));
        self.ssh.cursor = next.copied().unwrap_or_default();
        self.ssh.removing = false;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Start to edit `spot`: the field gets its text.
    fn edit_ssh(&mut self, spot: Spot) -> Option<Edit> {
        self.ssh.other.clear();
        let (edit, text) = match spot {
            Spot::AddTarget => (Edit::NewTarget, String::new()),
            Spot::AddOption => (Edit::NewOption(Cell::Key), String::new()),
            Spot::Field(field) => {
                let text = field.text(self.target()?.1).unwrap_or_default();
                (Edit::Field(field), text)
            }
            Spot::Option(slot) => {
                let (key, value) = self.ssh_options().1?.at(slot)?;
                let (key, value) = (key.to_owned(), value.to_owned());
                self.ssh.other = key;
                (Edit::Option(slot, Cell::Value), value)
            }
            Spot::Drop => {
                let value = self.revision.values.get(Scalar::DropSilent);
                (Edit::Drop, value.to_string())
            }
            _ => return None,
        };
        self.field = text;
        Some(edit)
    }
}

impl AppState {
    /// Take in what other threads found out for the SSH pages, and ask what is
    /// needed now.
    pub(crate) fn poll_ssh(&mut self) {
        let refused = self
            .settings_ui
            .as_ref()
            .is_some_and(|draft| draft.ssh.refusal.is_some());
        if !refused && self.settings.refusal.is_some() {
            self.settings.forget_refusal();
            self.dirty = true;
        }
        let Some(draft) = self.settings_ui.as_deref_mut() else {
            // A target that was deleted or renamed has no page with Forget.
            if let Some(ssh) = &self.ssh {
                let targets = &self.settings.applied.ssh.targets;
                ssh.vault()
                    .keep_targets(|name| targets.iter().any(|target| target.name == name));
            }
            return;
        };
        if draft.section() != Section::Ssh {
            return;
        }
        let focus = draft.focus();
        let before = draft.ssh_places();
        let button = draft.ssh_test_button();
        let mut news = Vec::new();
        let mut changed = draft.ssh.poll(self.ssh.as_ref(), &draft.revision);
        if let Some(test) = &mut draft.ssh.test {
            changed |= test.poll(&mut news);
            if !test.is_about(&draft.revision.ssh_config()) {
                // It says nothing about what the page shows now.
                draft.ssh.test = None;
                changed = true;
            }
        }
        if changed {
            // A click that is being made ends on the layout it began on, or
            // does nothing. It must not get lost to a line of text.
            if draft.ssh_places() != before {
                draft.settle_ssh(0);
            }
            let (now, list) = (draft.focus(), draft.page == Page::List);
            let pressed = button.map(Control::SettingsButton);
            let button = draft.ssh_test_button().map(Control::SettingsButton);
            let own = self.focus_below();
            // The focus was on the row with the cursor, or on Back because
            // there was no row yet.
            if *own == Some(focus) && list {
                *own = Some(now);
            }
            if own.is_some() && *own == pressed {
                *own = button.or(Some(now));
            }
            self.dirty = true;
        }
        for news in news {
            match news {
                News::Ask(about) => self.ask(about),
                News::Refused(refusal) => self.refused_test(refusal),
            }
        }
    }

    /// Show a refused option where a refused save shows it: under its row.
    fn refused_test(&mut self, refusal: Refusal) {
        let Some(draft) = self.settings_ui.as_deref_mut() else {
            return;
        };
        if draft.page == Page::List && refusal.origin.is_some() {
            draft.show_refusal(Some(refusal));
            let focus = draft.focus();
            *self.focus_below() = Some(focus);
        }
    }

    /// Start a login to the target of the page, or end the one that runs.
    pub(super) fn settings_test(&mut self) {
        let Some(draft) = self.settings_ui.as_deref_mut() else {
            return;
        };
        match (&mut draft.ssh.test, &self.ssh) {
            (Some(test), _) if test.is_running() => test.stop(),
            (_, Some(ssh)) => {
                let Some(owner) = draft.ssh.owner(&draft.revision) else {
                    return;
                };
                let config = draft.revision.ssh_config();
                draft.ssh.test = Some(Test::start(ssh, owner, config));
                draft.ssh.refusal = None;
            }
            (_, None) => return,
        }
        // The page shows its first line, which tells of the test.
        draft.ssh.cursor = Spot::Test;
        draft.ssh.removing = false;
        draft.settle_ssh(0);
        self.focus = draft.ssh_test_button().map(Control::SettingsButton);
        self.dirty = true;
    }

    /// Activate a row of an SSH page, or its `[ - ]`.
    pub(crate) fn settings_ssh(&mut self, control: Control, layout: &LayoutSnapshot) {
        let Some(draft) = self.settings_ui.as_deref_mut() else {
            return;
        };
        if !layout.contains(control) || !draft.ssh_shown() {
            return;
        }
        if draft.page != Page::List {
            // Another row's field or question is open: that comes first.
            self.focus = Some(draft.focus());
            self.dirty = true;
            return;
        }
        let writable = draft.ssh.writable;
        draft.feedback = None;
        if control == Control::SettingsSsh(Spot::Test) {
            draft.ssh.cursor = Spot::Test;
            draft.ssh.removing = false;
            self.dirty = true;
            // While it runs, there is nothing to say yet.
            if let Some(test) = draft.ssh.test.as_ref().filter(|test| !test.is_running()) {
                let text = test.lines().join("\n");
                self.open_settings_diagnostic(text, control);
            }
            return;
        }
        let page = match control {
            Control::SettingsSshRemove(spot) => {
                draft.ssh.cursor = spot;
                draft.ssh.removing = true;
                if writable {
                    Page::SshDelete(spot)
                } else {
                    Page::List
                }
            }
            Control::SettingsSsh(spot) => {
                draft.ssh.cursor = spot;
                draft.ssh.removing = false;
                match (spot, draft.ssh.view.of()) {
                    (Spot::Target(index), _) => draft.open_ssh(View::Target(index)),
                    (Spot::Host(index), _) => draft.open_ssh(View::Host(index)),
                    (Spot::More, Some(Of::Target(index))) => draft.open_ssh(View::More(index)),
                    (Spot::Effect, Some(of)) => draft.open_ssh(View::Effect(of)),
                    (Spot::All, Some(of)) => draft.open_ssh(View::All(of)),
                    (Spot::Forget, _) => {
                        if let (Some(ssh), Some(owner)) =
                            (&self.ssh, draft.ssh.owner(&draft.revision))
                        {
                            ssh.vault().forget_owner(&owner);
                        }
                        draft.ssh.remembers = false;
                        draft.settle_ssh(0);
                    }
                    (Spot::Adopt, Some(of)) if writable => {
                        let name = draft.ssh.name(of, &draft.revision).map(str::to_owned);
                        if let Some(name) = name {
                            draft.feedback = draft.add_target(&name).err();
                        }
                    }
                    _ => {}
                }
                let edit = writable.then(|| draft.edit_ssh(spot)).flatten();
                edit.map_or(Page::List, |edit| Page::Edit(Operation::Ssh(edit)))
            }
            _ => return,
        };
        self.switch_settings(page);
    }

    /// Edit the other cell of an option's row.
    pub(crate) fn settings_ssh_cell(&mut self) {
        // A paste that is still arriving belongs to the field it was made in.
        if self.field_paste.is_none()
            && let Some(draft) = self.settings_ui.as_deref_mut()
        {
            draft.swap_ssh_cells();
        }
        self.focus = Some(Control::SettingsField);
        self.dirty = true;
    }

    /// Move the focus from a row of an SSH page to its other part, to the page
    /// above or to the list of pages. `false` when the arrow key means another
    /// row.
    pub(super) fn settings_ssh_move(
        &mut self,
        movement: Movement,
        layout: &LayoutSnapshot,
    ) -> bool {
        let Some(compact) = layout.overlay.map(crate::ui::settings_compact) else {
            return false;
        };
        let on_row = matches!(
            self.focus,
            Some(Control::SettingsSsh(_) | Control::SettingsSshRemove(_))
        );
        let Some(draft) = self.settings_ui.as_deref_mut().filter(|_| on_row) else {
            return false;
        };
        let has_button = draft.ssh.writable && draft.ssh.cursor.removes();
        let mut focus = None;
        match movement {
            Movement::Right => draft.ssh.removing = false,
            Movement::Left if has_button && !draft.ssh.removing => draft.ssh.removing = true,
            Movement::Left if draft.ssh_deep() => {
                self.settings_up_level();
                return true;
            }
            Movement::Left if !compact => focus = Some(draft.section_focus()),
            Movement::Left => {}
            Movement::Up if compact && draft.ssh_spots().first() == Some(&draft.ssh.cursor) => {
                let group = draft.section_focus();
                focus = Some(if layout.contains(group) {
                    group
                } else {
                    Control::SettingsSection(Section::Ssh)
                });
            }
            _ => return false,
        }
        self.focus = focus.or(Some(draft.focus()));
        self.dirty = true;
        true
    }
}

#[cfg(test)]
pub(super) mod tests {
    //! The SSH pages as a user meets them: keys and clicks go in, and the drawn
    //! page and the settings file are looked at.

    use super::*;
    use crate::{
        command::Command, input::Input, runtime::reconcile_layout, settings::Location,
        ssh::tests::Fixture,
    };
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, layout::Rect, style::Color};
    use std::{
        fs,
        time::{Duration, Instant},
    };

    pub(crate) const WIDE_AREA: Rect = Rect::new(0, 0, 100, 30);
    pub(crate) const USUAL_AREA: Rect = Rect::new(0, 0, 80, 24);
    pub(crate) const SMALL_AREA: Rect = Rect::new(0, 0, 40, 8);

    /// Settings with the SSH section open.
    pub(crate) struct Panel {
        pub app: AppState,
        pub area: Rect,
        /// The layout on the screen. As in the program, a new one is made only
        /// when the state says that it changed.
        shown: LayoutSnapshot,
        config: tempfile::TempDir,
    }

    impl Panel {
        /// With `text` in the settings file.
        pub(crate) fn new(ssh: Option<Ssh>, text: &str) -> Self {
            let config = tempfile::tempdir().unwrap();
            fs::write(config.path().join("config.toml"), text).unwrap();
            let mut app = AppState::new();
            app.config_location = Location::isolated(config.path().to_owned());
            app.settings.startup(&app.config_location);
            app.ssh = ssh;
            let mut panel = Self {
                shown: LayoutSnapshot::for_app(WIDE_AREA, &app, 1),
                app,
                area: WIDE_AREA,
                config,
            };
            panel.until(|panel| !panel.app.settings.starting);
            assert_eq!(panel.app.settings.diagnostic, None);
            panel.show();
            panel
        }

        /// Open Settings at the SSH section.
        fn show(&mut self) {
            self.app.open_settings();
            let layout = self.layout();
            self.app.settings_section(Section::Ssh, &layout);
            self.app.focus = Some(self.draft().focus());
            self.until(|panel| {
                panel.draft().ssh.read && panel.draft().ssh.asked.computer.is_none()
            });
        }

        pub(crate) fn draft(&self) -> &Draft {
            self.app.settings_ui.as_deref().expect("Settings is open")
        }

        pub(crate) fn until(&mut self, done: impl Fn(&Self) -> bool) {
            let end = Instant::now() + crate::test_support::timeout();
            loop {
                self.app.poll_settings(None);
                if done(self) {
                    return;
                }
                assert!(Instant::now() < end, "{}", self.screen().join("\n"));
                thread::sleep(Duration::from_millis(2));
            }
        }

        pub(crate) fn layout(&mut self) -> LayoutSnapshot {
            reconcile_layout(self.area, &mut self.app, &mut self.shown);
            self.shown.clone()
        }

        pub(crate) fn draw(&mut self) -> Buffer {
            let layout = self.layout();
            let dialog = self.app.question();
            let focus = dialog.map(|dialog| Control::Question(dialog.focus));
            let focus = focus.or(self.app.focus).expect("a focus");
            assert!(layout.contains(focus), "{focus:?} is not on the screen");
            let backend = TestBackend::new(self.area.width, self.area.height);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| crate::ui::render(frame, &self.app, &layout))
                .unwrap();
            terminal.backend().buffer().clone()
        }

        pub(crate) fn screen(&mut self) -> Vec<String> {
            let buffer = self.draw();
            let line = |y| (0..buffer.area.width).map(move |x| (x, y));
            (0..buffer.area.height)
                .map(|y| line(y).map(|place| buffer[place].symbol()).collect())
                .collect()
        }

        /// The lines of the page, without the ones after its last text.
        pub(crate) fn page(&mut self) -> Vec<String> {
            let screen = self.screen();
            let layout = self.layout();
            let pane = layout.overlay.unwrap();
            let compact = crate::ui::settings_compact(pane);
            let left = usize::from(pane.x) + if compact { 1 } else { 23 };
            let lines =
                usize::from(pane.y) + 1 + usize::from(compact)..usize::from(pane.bottom()) - 2;
            let inside = usize::from(pane.width) - 2 - if compact { 0 } else { 22 };
            let mut page: Vec<String> = screen[lines]
                .iter()
                .map(|line| line.chars().skip(left).take(inside).collect::<String>())
                .map(|line| line.trim_end().to_owned())
                .collect();
            while page.last().is_some_and(String::is_empty) {
                page.pop();
            }
            page
        }

        pub(crate) fn title(&mut self) -> String {
            let title = self
                .screen()
                .remove(self.layout().overlay.unwrap().y.into());
            title.trim_matches(['┌', '─', '┐', ' ']).to_owned()
        }

        /// The last line of the pane, where messages are.
        pub(crate) fn message(&mut self) -> String {
            let bottom = self.layout().overlay.unwrap().bottom() - 1;
            let line = self.screen().remove(bottom.into());
            line.trim_matches(['└', '─', '┘', ' ']).to_owned()
        }

        pub(crate) fn footer(&mut self) -> String {
            let bottom = self.layout().overlay.unwrap().bottom() - 2;
            let line = self.screen().remove(bottom.into());
            line.trim_matches(['│', ' ']).to_owned()
        }

        pub(crate) fn press(&mut self, code: KeyCode) {
            let layout = self.layout();
            let key = KeyEvent::new(code, KeyModifiers::NONE);
            self.app.input(Input::Key(key), &layout);
            self.layout();
        }

        pub(crate) fn keys(&mut self, codes: &[KeyCode]) {
            for code in codes {
                self.press(*code);
            }
        }

        pub(crate) fn text(&mut self, text: &str) {
            for ch in text.chars() {
                self.press(KeyCode::Char(ch));
            }
        }

        /// Replace what the open field holds.
        pub(crate) fn replace(&mut self, text: &str) {
            while !self.draft().field.is_empty() {
                self.press(KeyCode::Backspace);
            }
            self.text(text);
        }

        pub(crate) fn click(&mut self, control: Control) {
            let layout = self.layout();
            let area = layout
                .target_area(control)
                .unwrap_or_else(|| panic!("{control:?} is not on the screen"));
            self.click_at(area.x + area.width.min(3) / 2, area.y);
        }

        fn click_at(&mut self, column: u16, row: u16) {
            for kind in [
                MouseEventKind::Down(MouseButton::Left),
                MouseEventKind::Up(MouseButton::Left),
            ] {
                self.mouse(kind, (column, row));
            }
        }

        fn mouse(&mut self, kind: MouseEventKind, (column, row): (u16, u16)) {
            let layout = self.layout();
            let mouse = MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            };
            self.app.input(Input::Pointer(mouse), &layout);
        }

        /// Put the cursor on `spot` and press Enter.
        pub(crate) fn enter(&mut self, spot: Spot) {
            let draft = self.app.settings_ui.as_deref_mut().unwrap();
            draft.ssh.cursor = spot;
            draft.ssh.removing = false;
            draft.generation += 1;
            self.app.focus = Some(draft.focus());
            self.press(KeyCode::Enter);
        }

        /// Show another page of the sidebar.
        fn group(&mut self, page: SshPage) {
            self.app.settings_group(Group::Ssh(page));
            self.app.focus = Some(self.draft().focus());
        }

        /// Save, and wait for what comes of it.
        pub(crate) fn save(&mut self) {
            self.command(Command::SaveSettings);
            self.until(|panel| {
                let draft = panel.app.settings_ui.as_deref();
                draft.is_none_or(|draft| !matches!(draft.page, Page::Writing { .. }))
            });
        }

        fn command(&mut self, command: Command) {
            let layout = self.layout();
            self.app.input(Input::Command(command), &layout);
        }

        fn file(&self) -> String {
            fs::read_to_string(self.config.path().join("config.toml")).unwrap()
        }

        /// Whether `text` is on the page in red.
        pub(crate) fn is_red(&mut self, text: &str) -> bool {
            let lines = self.screen();
            let row = lines.iter().position(|line| line.contains(text));
            let row = row.unwrap_or_else(|| panic!("no {text}: {}", lines.join("\n")));
            let column = lines[row].split(text).next().unwrap().chars().count();
            self.draw()[(column as u16, row as u16)].fg == Color::Red
        }
    }

    const TWO_TARGETS: &str = "\
[[ssh.targets]]
name = \"buildbox\"
host = \"buildbox.lan\"
user = \"rt\"

[[ssh.targets]]
name = \"nas\"
host = \"192.168.1.20\"
port = 2222
user = \"admin\"
";

    const HOSTS: &str = "\
Host web1
  HostName web1.example.com
  User rt
Host nas
  Port 22
Host db-staging
  HostName 10.0.4.17
  Port 2222
  User deploy
Host *
  User nobody
";

    /// C11: SSH is between Remote and Keyboard Shortcuts, its pages are listed
    /// under it, and they follow each other with the arrow keys.
    #[test]
    fn ssh_has_three_pages_in_the_sidebar() {
        let mut panel = Panel::new(None, "");
        let screen = panel.screen().join("\n");
        let sidebar: Vec<String> = (screen.lines())
            .map(|line| line.chars().skip(1).take(21).collect::<String>())
            .map(|line| line.trim_end().to_owned())
            .collect();
        let at = sidebar.iter().position(|line| line == "[SSH]").unwrap();
        assert_eq!(
            sidebar[at - 1..at + 5],
            [
                "[Remote]",
                "[SSH]",
                "  Targets",
                "  Global Options",
                "  Connection",
                "[Keyboard Shortcuts]"
            ]
        );
        assert!(panel.title().starts_with("Settings · SSH › Targets · "));
        panel.app.focus = Some(Control::SettingsSection(Section::Ssh));
        let group = |page| Some(Control::SettingsGroup(Group::Ssh(page)));
        for (page, title) in [
            (SshPage::Targets, "Settings · SSH › Targets · "),
            (SshPage::Options, "Settings · SSH › Global Options · "),
            (SshPage::Connection, "Settings · SSH › Connection · "),
        ] {
            panel.press(KeyCode::Down);
            assert_eq!(panel.app.focus, group(page));
            assert!(panel.title().starts_with(title), "{}", panel.title());
        }
        panel.press(KeyCode::Down);
        assert_eq!(panel.draft().section(), Section::Keyboard);
        panel.press(KeyCode::Up);
        assert_eq!(panel.draft().section(), Section::Ssh);
    }

    /// C11: a narrow pane shows the section in its header and the pages in a
    /// selector, down to the smallest window.
    #[test]
    fn a_narrow_pane_selects_the_pages_above_the_rows() {
        let mut panel = Panel::new(None, TWO_TARGETS);
        panel.area = Rect::new(0, 0, 60, 16);
        assert!(panel.screen().join("\n").contains("[Remote] [SSH] [Keys]"));
        assert_eq!(
            panel.page()[..5],
            [
                "[‹] [Targets]        [›]",
                "Targets stored by ede",
                "> + <",
                "[ - ] buildbox      rt@buildbox.lan                      ›",
                "[ - ] nas           admin@192.168.1.20:2222              ›"
            ]
        );
        panel.press(KeyCode::Up);
        let targets = Control::SettingsGroup(Group::Ssh(SshPage::Targets));
        assert_eq!(panel.app.focus, Some(targets));
        panel.press(KeyCode::Right);
        assert!(panel.title().contains("SSH › Global Options"));
        panel.press(KeyCode::Left);

        panel.area = SMALL_AREA;
        panel.press(KeyCode::Down);
        for _ in 0..3 {
            // The row with the focus is always drawn.
            panel.screen();
            panel.press(KeyCode::Down);
        }
        assert!(
            panel
                .page()
                .iter()
                .any(|line| line.starts_with("[ - ] nas"))
        );
        // A target's page has no selector, and the way back is a button.
        panel.press(KeyCode::Enter);
        assert!(panel.page()[0].starts_with("Server"), "{:?}", panel.page());
        assert!(panel.screen().join("\n").contains("[Back]"));
        for _ in 0..FIELDS.iter().map(|(_, fields)| fields.len()).sum::<usize>() + 2 {
            panel.screen();
            panel.press(KeyCode::Down);
        }
        assert_eq!(panel.app.focus, Some(Control::SettingsSsh(Spot::Effect)));
        // Up on the first row leads to the section.
        panel.keys(&[KeyCode::Home, KeyCode::Up]);
        let section = Control::SettingsSection(Section::Ssh);
        assert_eq!(panel.app.focus, Some(section));
    }

    /// C11: both lists, with a host that is in both listed once.
    #[test]
    fn targets_come_before_the_hosts_of_the_ssh_config() {
        let fixture = Fixture::script("OpenSSH_9.6p1", "exit 1\n");
        fixture.user(HOSTS);
        let mut panel = Panel::new(Some(fixture.ssh()), TWO_TARGETS);
        let row = |text: &str| format!("{text:<75}›");
        assert_eq!(
            panel.page(),
            [
                "Targets stored by ede".to_owned(),
                "> + <".to_owned(),
                row("[ - ] buildbox      rt@buildbox.lan"),
                row("[ - ] nas           admin@192.168.1.20:2222 · also in ssh config"),
                "Hosts from your ssh config".to_owned(),
                row("      web1          rt@web1.example.com"),
                row("      db-staging    deploy@10.0.4.17:2222"),
            ]
        );
        let buffer = panel.draw();
        let add = panel.layout();
        let add = add
            .target_area(Control::SettingsSsh(Spot::AddTarget))
            .unwrap();
        assert_eq!(panel.app.focus, Some(Control::SettingsSsh(Spot::AddTarget)));
        assert_eq!(buffer[(add.x, add.y)].symbol(), ">");
        // Down goes through both lists.
        let mut visited = Vec::new();
        for _ in 0..5 {
            panel.press(KeyCode::Down);
            visited.push(panel.draft().ssh.cursor);
        }
        let last = Spot::Host(2);
        let (targets, hosts) = ([Spot::Target(0), Spot::Target(1)], [Spot::Host(0), last]);
        assert_eq!(visited, [&targets[..], &hosts, &[last]].concat());

        // Names are compared as `ssh` does: `Web1` is not `web1` to it.
        let mut other = Panel::new(Some(fixture.ssh()), "[[ssh.targets]]\nname = \"Web1\"\n");
        let page = other.page();
        assert_eq!(page[2], row("[ - ] Web1"));
        assert_eq!(page[4], row("      web1          rt@web1.example.com"));
    }

    /// C11: without hosts and targets the page says so.
    #[test]
    fn an_empty_list_of_hosts_is_named() {
        let fixture = Fixture::script("OpenSSH_9.6p1", "exit 1\n");
        let mut panel = Panel::new(Some(fixture.ssh()), "");
        let empty = [
            "Targets stored by ede",
            "> + <",
            "Hosts from your ssh config",
            " No hosts found in ~/.ssh/config",
        ];
        assert_eq!(panel.page(), empty);
        // Hosts that only have a target of ede are not listed, but found.
        fixture.user("Host nas\n");
        let mut panel = Panel::new(Some(fixture.ssh()), TWO_TARGETS);
        assert_eq!(panel.page().last().unwrap(), "Hosts from your ssh config");
    }

    /// C11, C12: a target is added by its name, and its rows are edited in place.
    /// The settings file holds what was typed.
    #[test]
    fn a_target_is_added_and_edited_in_place() {
        let mut panel = Panel::new(None, "");
        panel.press(KeyCode::Enter);
        assert_eq!(panel.app.focus, Some(Control::SettingsField));
        let row = panel.page().remove(1);
        assert!(row.ends_with("[Add] [Cancel]"), "{row}");
        panel.text(" buildbox ");
        assert!(panel.title().ends_with("*"), "{}", panel.title());
        panel.press(KeyCode::Enter);
        assert!(
            panel
                .title()
                .starts_with("Settings · SSH › Targets › buildbox · ")
        );
        let field = |field| Some(Control::SettingsSsh(Spot::Field(field)));
        assert_eq!(panel.app.focus, field(Field::Host));
        assert_eq!(
            panel.page(),
            [
                "Server",
                " Name                      buildbox",
                ">Host                      (not set)",
                " Port                      22 (default)",
                " User                      (not set)",
                "Keys and identity",
                " Key file                  (not set)",
                " Jump host                 (not set)",
                " UserKnownHostsFile        (not set)",
                " StrictHostKeyChecking     (not set)",
                "Algorithms",
                " Ciphers                   (not set)",
                " KexAlgorithms             (not set)",
                " HostKeyAlgorithms         (not set)",
                " MACs                      (not set)",
                " PubkeyAcceptedAlgorithms  (not set)",
                "Connection",
                " Drop a silent connection after (s)  (not set)",
                "Other",
                " More options (0) ›",
                " Values in effect ›",
            ]
        );
        assert!(panel.footer().starts_with("[Back]"), "{}", panel.footer());
        assert!(!panel.footer().contains("Reload"));

        // Host, Port, User, the key file and the drop time.
        let down = [KeyCode::Down];
        panel.press(KeyCode::Enter);
        let row = panel.page().remove(2);
        assert!(
            row.starts_with(">Host") && row.ends_with("[Save] [Cancel]"),
            "{row}"
        );
        panel.text("buildbox.lan");
        panel.press(KeyCode::Enter);
        assert_eq!(panel.app.focus, field(Field::Host));
        panel.keys(&down);
        panel.press(KeyCode::Enter);
        panel.text("70000");
        panel.press(KeyCode::Enter);
        assert_eq!(
            panel.app.focus,
            Some(Control::SettingsField),
            "it stays open"
        );
        assert!(
            panel.is_red("Enter a whole number from 1 to 65,535"),
            "{:?}",
            panel.page()
        );
        panel.replace("2222");
        panel.press(KeyCode::Enter);
        panel.keys(&down);
        panel.press(KeyCode::Enter);
        panel.text("rt");
        panel.press(KeyCode::Enter);
        panel.keys(&down);
        panel.press(KeyCode::Enter);
        panel.text("~/.ssh/id_ed25519");
        panel.press(KeyCode::Enter);
        panel.enter(Spot::Field(Field::DropAfter));
        panel.text("4");
        panel.press(KeyCode::Enter);
        assert!(panel.is_red("Enter a whole number from 5 to 3,600"));
        panel.replace("20");
        panel.press(KeyCode::Enter);
        let page = panel.page();
        assert_eq!(page[2], " Host                      buildbox.lan");
        assert_eq!(page[3], " Port                      2222");
        assert_eq!(page[6], " Key file                  ~/.ssh/id_ed25519");
        assert_eq!(page[17], ">Drop a silent connection after (s)  20");

        panel.save();
        assert!(!panel.title().contains('*'), "{}", panel.title());
        assert!(panel.title().contains("› buildbox"), "the page stays open");
        assert_eq!(
            panel.file(),
            "[[ssh.targets]]\nname = \"buildbox\"\nhost = \"buildbox.lan\"\nport = 2222\n\
             user = \"rt\"\ndrop_silent_after_seconds = 20\n\n[ssh.targets.options]\n\
             IdentityFile = \"~/.ssh/id_ed25519\"\n"
        );

        // An empty value is one that is not set.
        for field in [
            Field::Host,
            Field::Port,
            Field::User,
            Field::Option(KEY_FILE),
            Field::DropAfter,
        ] {
            panel.enter(Spot::Field(field));
            panel.replace("  ");
            panel.press(KeyCode::Enter);
        }
        panel.save();
        assert_eq!(panel.file(), "[[ssh.targets]]\nname = \"buildbox\"\n");
        // Back leads to the row of the target.
        panel.press(KeyCode::Esc);
        let target = Control::SettingsSsh(Spot::Target(0));
        assert_eq!(panel.app.focus, Some(target));
        assert!(panel.title().starts_with("Settings · SSH › Targets · "));
    }

    /// C5: a name is checked, used once, and never changes the target it belongs
    /// to when it is refused.
    #[test]
    fn a_name_is_used_once() {
        let mut panel = Panel::new(None, TWO_TARGETS);
        for (name, reason) in [
            ("BuildBox", "buildbox is already listed"),
            ("-x", "A name has 1 to 64 letters, digits, dots, _ and -"),
            ("a b", "A name has 1 to 64 letters, digits, dots, _ and -"),
        ] {
            panel.enter(Spot::AddTarget);
            panel.text(name);
            panel.press(KeyCode::Enter);
            assert!(panel.is_red(reason), "{name}: {:?}", panel.page());
            assert_eq!(panel.message(), "", "said once");
            panel.press(KeyCode::Esc);
            assert_eq!(panel.draft().revision.ssh.targets.len(), 2);
            assert!(!panel.page().join("\n").contains(reason));
        }
        // Nothing typed is no target.
        panel.keys(&[KeyCode::Enter, KeyCode::Enter]);
        assert_eq!(panel.draft().revision.ssh.targets.len(), 2);
        assert!(!panel.draft().dirty());

        panel.enter(Spot::Target(1));
        panel.enter(Spot::Field(Field::Name));
        panel.replace("BUILDBOX");
        panel.press(KeyCode::Enter);
        assert!(panel.is_red("buildbox is already listed"));
        panel.replace("NAS");
        panel.press(KeyCode::Enter);
        assert!(panel.title().contains("Targets › NAS"), "{}", panel.title());
        // An empty name is refused, too.
        panel.enter(Spot::Field(Field::Name));
        panel.replace("");
        panel.press(KeyCode::Enter);
        assert_eq!(panel.app.focus, Some(Control::SettingsField));
        assert_eq!(panel.draft().revision.ssh.targets[1].name, "NAS");
    }

    /// C5: there is room for 256 targets.
    #[test]
    fn the_number_of_targets_has_a_limit() {
        let targets: String = (0..TARGETS)
            .map(|index| format!("[[ssh.targets]]\nname = \"t{index}\"\n"))
            .collect();
        let mut panel = Panel::new(None, &targets);
        panel.enter(Spot::AddTarget);
        panel.text("one-more");
        panel.press(KeyCode::Enter);
        assert!(panel.is_red("At most 256 targets"));
    }

    /// C11: `[ - ]` and Delete ask first, and the focus goes to the next row.
    #[test]
    fn a_target_is_deleted_after_a_question() {
        let mut panel = Panel::new(None, TWO_TARGETS);
        panel.keys(&[KeyCode::Down, KeyCode::Left]);
        let remove = Control::SettingsSshRemove(Spot::Target(0));
        assert_eq!(panel.app.focus, Some(remove));
        // Up and down keep to the buttons, right goes back to the text.
        panel.press(KeyCode::Down);
        let next = Control::SettingsSshRemove(Spot::Target(1));
        assert_eq!(panel.app.focus, Some(next));
        panel.keys(&[KeyCode::Up, KeyCode::Right]);
        let text = Control::SettingsSsh(Spot::Target(0));
        assert_eq!(panel.app.focus, Some(text));
        panel.keys(&[KeyCode::Left, KeyCode::Enter]);
        let row = panel.page().remove(2);
        assert_eq!(
            row,
            format!(
                "{:<59}[Delete] >Cancel<",
                "      buildbox      rt@buildbox.lan"
            )
        );
        panel.press(KeyCode::Enter);
        assert_eq!(
            panel.draft().revision.ssh.targets.len(),
            2,
            "Cancel is chosen"
        );

        // A click on the page in the sidebar is no answer. The question goes.
        panel.press(KeyCode::Delete);
        panel.click(Control::SettingsGroup(Group::Ssh(SshPage::Targets)));
        assert_eq!(panel.draft().page, Page::List);
        assert_eq!(panel.draft().revision.ssh.targets.len(), 2);

        panel.enter(Spot::AddTarget);
        panel.keys(&[KeyCode::Esc, KeyCode::Down, KeyCode::Delete]);
        assert_eq!(panel.draft().page, Page::SshDelete(Spot::Target(0)));
        panel.click(Control::SettingsButton(Button::RowDelete));
        assert_eq!(
            panel.app.focus,
            Some(text),
            "the next target took its place"
        );
        assert_eq!(panel.draft().revision.ssh.targets[0].name, "nas");
        panel.press(KeyCode::Delete);
        panel.click(Control::SettingsButton(Button::RowDelete));
        assert_eq!(panel.app.focus, Some(Control::SettingsSsh(Spot::AddTarget)));
        panel.save();
        assert_eq!(panel.file(), "");
    }

    /// C11: an option has a field for its name and one for its value.
    #[test]
    fn options_are_added_edited_and_deleted() {
        let mut panel = Panel::new(None, "");
        panel.group(SshPage::Options);
        let note = " Used for every SSH connection unless the target or your ssh config sets the";
        assert_eq!(
            panel.page(),
            [note, " option", ">+<"].map(|line| line.replace(">+<", "> + <"))
        );
        panel.press(KeyCode::Enter);
        let row = panel.page().remove(2);
        assert_eq!(
            row,
            format!("{:<32}{:<30}[Add] [Cancel]", "      Key", "Value"),
            "empty fields say what belongs in them"
        );
        panel.text("AddKeysToAgent");
        // The value is missing: Enter goes there.
        panel.press(KeyCode::Enter);
        assert_eq!(panel.draft().ssh.other, "AddKeysToAgent");
        panel.text("yes");
        panel.press(KeyCode::Enter);
        let option = |setting, value| Spot::Option(Slot { setting, value });
        assert_eq!(panel.app.focus, Some(Control::SettingsSsh(option(0, 0))));
        assert_eq!(panel.page()[3], "[ - ] AddKeysToAgent            yes");

        // Tab and Shift+Tab go through both fields and the buttons.
        panel.enter(Spot::AddOption);
        panel.text("IdentityFile");
        panel.press(KeyCode::Tab);
        panel.text("~/.ssh/id_ed25519");
        panel.press(KeyCode::BackTab);
        assert_eq!(panel.draft().field, "IdentityFile");
        panel.keys(&[KeyCode::Tab, KeyCode::Tab]);
        let add = Control::SettingsButton(Button::RowAdd);
        assert_eq!(panel.app.focus, Some(add));
        panel.press(KeyCode::Enter);
        assert_eq!(
            panel.page()[4],
            "[ - ] IdentityFile              ~/.ssh/id_ed25519"
        );
        // An option that adds up can have a second value; another one not.
        panel.enter(Spot::AddOption);
        panel.text("identityfile");
        panel.press(KeyCode::Tab);
        panel.text("~/.ssh/id_work");
        panel.press(KeyCode::Enter);
        assert_eq!(panel.app.focus, Some(Control::SettingsSsh(option(1, 1))));
        panel.enter(Spot::AddOption);
        panel.text("addkeystoagent");
        panel.press(KeyCode::Tab);
        panel.text("no");
        panel.press(KeyCode::Enter);
        assert!(
            panel.is_red("addkeystoagent is already set"),
            "{:?}",
            panel.page()
        );
        panel.press(KeyCode::Esc);

        // Enter on a row edits its value; its name is a click or Shift+Tab away.
        panel.enter(option(0, 0));
        assert_eq!(panel.draft().field, "yes");
        let row = panel.page().remove(3);
        assert!(
            row.starts_with("      AddKeysToAgent            yes"),
            "{row}"
        );
        assert!(row.ends_with("[Save] [Cancel]"), "{row}");
        panel.click(Control::SettingsSshCell);
        assert_eq!(panel.draft().field, "AddKeysToAgent");
        assert_eq!(panel.app.focus, Some(Control::SettingsField));
        panel.replace("Compression");
        panel.press(KeyCode::Enter);
        panel.save();
        assert_eq!(
            panel.file(),
            "[ssh.options]\nCompression = \"yes\"\n\
             IdentityFile = [\"~/.ssh/id_ed25519\", \"~/.ssh/id_work\"]\n"
        );
        panel.app.focus = Some(panel.draft().focus());
        panel.enter(option(1, 0));
        panel.press(KeyCode::Esc);
        panel.press(KeyCode::Delete);
        panel.click(Control::SettingsButton(Button::RowDelete));
        panel.save();
        assert!(!panel.file().contains("id_ed25519"), "{}", panel.file());
    }

    /// C5: what an option can not be, each with its reason under the row.
    #[test]
    fn a_refused_option_says_why_under_its_row() {
        let mut panel = Panel::new(None, TWO_TARGETS);
        let refused = |panel: &mut Panel, key: &str, reason: &str| {
            panel.enter(Spot::AddOption);
            panel.text(key);
            panel.press(KeyCode::Tab);
            panel.text("x");
            panel.press(KeyCode::Enter);
            assert!(panel.is_red(reason), "{key}: {:?}", panel.page());
            panel.press(KeyCode::Esc);
        };
        panel.group(SshPage::Options);
        let drop = "Use \"Drop a silent connection after\" instead.";
        refused(
            &mut panel,
            "Host",
            "Host is not an option. Add a target instead.",
        );
        refused(&mut panel, "ServerAliveInterval", drop);
        refused(
            &mut panel,
            "RemoteCommand",
            "ede sets RemoteCommand itself for its connections.",
        );
        panel.group(SshPage::Targets);
        panel.enter(Spot::Target(0));
        panel.enter(Spot::More);
        assert!(panel.title().contains("buildbox › More options"));
        refused(&mut panel, "user", "Use the User row of the target.");
        refused(&mut panel, "HostName", "Use the Host row of the target.");
        assert!(!panel.draft().dirty());
    }

    /// C11: an option with a row on the target's page is shown there however it was
    /// entered, and only its further values are among the others.
    #[test]
    fn an_option_with_a_row_of_its_own_is_shown_there() {
        let mut panel = Panel::new(None, TWO_TARGETS);
        panel.enter(Spot::Target(0));
        panel.enter(Spot::More);
        let mut add = |key: &str, value: &str| {
            panel.enter(Spot::AddOption);
            panel.text(key);
            panel.press(KeyCode::Tab);
            panel.text(value);
            panel.press(KeyCode::Enter);
            (panel.page(), panel.message())
        };
        let (page, message) = add("proxyjump", "bastion");
        assert_eq!(page, ["> + <"]);
        assert_eq!(
            message,
            "Jump host has a row of its own on the target's page"
        );
        let (page, message) = add("Compression", "yes");
        assert_eq!(page, ["[ + ]", "[ - ] Compression               yes"]);
        assert_eq!(message, "");
        add("IdentityFile", "~/.ssh/a");
        let (page, _) = add("IdentityFile", "~/.ssh/b");
        assert_eq!(page[2], "[ - ] IdentityFile              ~/.ssh/b");
        panel.press(KeyCode::Esc);
        let page = panel.page();
        assert!(page.contains(&" Key file                  ~/.ssh/a".to_owned()));
        assert!(page.contains(&" Jump host                 bastion".to_owned()));
        assert!(page.contains(&">More options (2) ›".to_owned()), "{page:?}");
    }

    /// C11, C3: the general drop time has its page, with its range and what it does.
    #[test]
    fn the_connection_page_sets_the_general_drop_time() {
        let mut panel = Panel::new(None, "");
        panel.group(SshPage::Connection);
        assert_eq!(
            panel.page(),
            [
                "Dropped connections",
                ">Drop a silent connection after (s)  45 (default)   5–3,600",
                " ede asks the server for a sign of life and drops the connection when none",
                " arrives in this time. Your ssh config and a target's own value come first.",
                " Applies at the next login to each server.",
            ]
        );
        panel.press(KeyCode::Enter);
        assert_eq!(panel.draft().field, "45");
        assert!(!panel.draft().dirty());
        panel.replace("3601");
        panel.press(KeyCode::Enter);
        assert!(panel.is_red("Enter a whole number from 5 to 3,600"));
        panel.replace("1200");
        panel.press(KeyCode::Enter);
        let row = " Drop a silent connection after (s)  1,200   5–3,600".replacen(' ', ">", 1);
        assert_eq!(panel.page()[1], row);
        panel.save();
        assert_eq!(panel.file(), "[ssh]\ndrop_silent_after_seconds = 1200\n");
    }

    /// C10: Restore Defaults keeps the targets and says so.
    #[test]
    fn restoring_the_defaults_keeps_the_targets() {
        let text = format!(
            "[ssh]\ndrop_silent_after_seconds = 9\n\n[ssh.options]\nCompression = \"yes\"\n\n{TWO_TARGETS}"
        );
        let mut panel = Panel::new(None, &text);
        panel.group(SshPage::Options);
        panel.command(Command::RestoreDefaults);
        assert_eq!(panel.message(), "Targets stored by ede are kept.");
        assert_eq!(panel.page().last().unwrap(), "> + <");
        panel.save();
        assert_eq!(panel.file(), format!("[ssh]\n\n{TWO_TARGETS}"));
        // Without targets there is nothing to say.
        let mut panel = Panel::new(None, "[ssh]\ndrop_silent_after_seconds = 9\n");
        panel.command(Command::RestoreDefaults);
        assert_eq!(panel.message(), "");
    }

    /// C3, C11: what `ssh` will use, for a target and for a host of the ssh config,
    /// with the way there and back.
    #[test]
    fn values_in_effect_are_those_of_ssh() {
        let Some(fixture) = Fixture::real() else {
            return;
        };
        fixture.user(
            "Host web1\n  HostName web1.example.com\n  User rt\n  ServerAliveInterval 20\n  \
             IdentityFile ~/.ssh/one\n  IdentityFile ~/.ssh/two\n  StrictHostKeyChecking no\n",
        );
        let mut panel = Panel::new(Some(fixture.ssh()), TWO_TARGETS);
        panel.enter(Spot::Host(0));
        assert_eq!(
            panel.page(),
            [
                " From your ssh config. ede does not change that file.",
                ">Values in effect ›",
                " [Add ede options for this host]",
            ]
        );
        assert!(
            panel.title().contains("Targets › web1 ·"),
            "{}",
            panel.title()
        );
        panel.press(KeyCode::Enter);
        assert!(panel.title().contains("web1 › Values in effect"));
        assert_eq!(panel.page(), ["What ssh will use for web1", " Asking ssh…"]);
        let back = Control::SettingsButton(Button::Back);
        assert_eq!(panel.app.focus, Some(back));
        panel.until(|panel| panel.draft().ssh.effect.is_some());
        let page = panel.page();
        let expected = [
            "What ssh will use for web1",
            ">Host                      web1.example.com",
            " Port                      22",
            " User                      rt",
            " Key files                 ~/.ssh/one, ~/.ssh/two",
            " Jump host                 none",
            " UserKnownHostsFile        ~/.ssh/known_hosts ~/.ssh/known_hosts2",
            " StrictHostKeyChecking     no",
        ];
        // Versions of `ssh` differ in whether they write the home folder as `~`.
        for (line, expected) in page.iter().zip(expected) {
            if !expected.contains('~') {
                assert_eq!(line, expected);
            }
        }
        let line = |start: &str| {
            let line = page.iter().find(|line| line.starts_with(start));
            line.unwrap_or_else(|| panic!("no {start}: {page:#?}"))
                .clone()
        };
        assert!(line(" Key files").contains("/one, ") && line(" Key files").ends_with("/two"));
        assert!(line(" Ciphers  ").ends_with('…'), "{page:#?}");
        assert_eq!(
            line(" Drop a silent"),
            " Drop a silent connection after  60 s (ServerAliveInterval 20 × 3)"
        );
        // The last row opens all values, by key.
        panel.press(KeyCode::End);
        panel.press(KeyCode::Enter);
        assert!(panel.title().contains("Values in effect › All values"));
        let Some(Effect::Values { all, .. }) = &panel.draft().ssh.effect else {
            panic!("the values are kept");
        };
        let (count, first) = (all.len(), all[0].clone());
        assert!(all.is_sorted_by_key(|(key, _)| key.to_ascii_lowercase()));
        assert_eq!(line(" All values"), format!(" All values ({count}) ›"));
        assert!(count > 40, "{count}");
        assert!(panel.page()[1].starts_with(&format!(">{}", first.0)));
        panel.press(KeyCode::End);
        assert_eq!(panel.draft().ssh.cursor, Spot::Value(count - 1));
        panel.screen();
        // Nothing on it can be changed.
        panel.press(KeyCode::Enter);
        assert_eq!(panel.draft().page, Page::List);
        assert!(!panel.draft().dirty());
        for title in [
            "web1 › Values in effect ·",
            "Targets › web1 ·",
            "SSH › Targets ·",
        ] {
            panel.press(KeyCode::Esc);
            assert!(panel.title().contains(title), "{}", panel.title());
        }
        assert_eq!(panel.app.focus, Some(Control::SettingsSsh(Spot::Host(0))));
    }

    /// C11: the draft is asked about as it stands, also before it is saved.
    #[test]
    fn values_in_effect_include_what_is_not_saved_yet() {
        let Some(fixture) = Fixture::real() else {
            return;
        };
        let mut panel = Panel::new(Some(fixture.ssh()), TWO_TARGETS);
        panel.enter(Spot::Target(0));
        for (host, shown) in [("first.lan", "first.lan"), ("second.lan", "second.lan")] {
            panel.enter(Spot::Field(Field::Host));
            panel.replace(host);
            panel.press(KeyCode::Enter);
            panel.enter(Spot::Effect);
            panel.until(|panel| panel.draft().ssh.effect.is_some());
            assert_eq!(
                panel.page()[1],
                format!(">Host                      {shown}")
            );
            panel.press(KeyCode::Left);
            assert_eq!(panel.app.focus, Some(Control::SettingsSsh(Spot::Effect)));
        }
        assert_eq!(panel.file(), TWO_TARGETS);
    }

    /// Nobody waits for the values once their page is left: `ssh` is ended.
    #[test]
    fn a_question_ends_with_its_page() {
        let fixture = Fixture::script("OpenSSH_9.6", "sleep 60\n");
        let mut panel = Panel::new(Some(fixture.ssh()), TWO_TARGETS);
        panel.enter(Spot::Target(0));
        panel.enter(Spot::Effect);
        panel.until(|panel| panel.draft().ssh.asked.values.is_some());
        let asked = panel.draft().ssh.asked.values.as_ref();
        let stop = Arc::clone(&asked.expect("a question").1.0);
        assert!(!stop.load(Ordering::Acquire));
        // There is no row yet: the focus is on [Back].
        panel.press(KeyCode::Enter);
        assert_eq!(panel.app.focus, Some(Control::SettingsSsh(Spot::Effect)));
        assert!(stop.load(Ordering::Acquire));
    }

    /// C11: in place of the values, why there are none.
    #[test]
    fn values_that_ssh_did_not_give_are_explained() {
        let Some(fixture) = Fixture::real() else {
            return;
        };
        let text = format!("{TWO_TARGETS}options = {{ Ciphers = \"rot13\" }}\n");
        let mut panel = Panel::new(Some(fixture.ssh()), &text);
        panel.enter(Spot::Target(1));
        panel.enter(Spot::Effect);
        panel.until(|panel| panel.draft().ssh.effect.is_some());
        let page = panel.page().join("\n");
        assert!(
            page.contains("nas · Ciphers: ssh: Bad SSH2 cipher spec 'rot13'"),
            "{page}"
        );
        assert!(panel.is_red("Bad SSH2"));
        assert!(!page.contains("All values"));

        // An `ssh` that takes too long. The question ends with the page.
        let config = Config::default();
        let Effect::Failed(late) = Effect::new(Answer::Late, &config) else {
            panic!("no values");
        };
        assert_eq!(late, "ssh did not answer in 5 seconds");
        let slow = Fixture::script("OpenSSH_9.6p1", "echo $$ > \"$0.pid\"; exec sleep 60\n");
        let mut panel = Panel::new(Some(slow.ssh()), TWO_TARGETS);
        panel.enter(Spot::Target(1));
        panel.enter(Spot::Effect);
        let started = slow.home.with_file_name("ssh.pid");
        panel.until(|_| fs::read_to_string(&started).is_ok_and(|pid| pid.ends_with('\n')));
        assert_eq!(panel.page()[1], " Asking ssh…");
        let pid = fs::read_to_string(&started).unwrap();
        let pid = nix::unistd::Pid::from_raw(pid.trim().parse().unwrap());
        panel.press(KeyCode::Esc);
        panel.until(|_| nix::sys::signal::kill(pid, None).is_err());
    }

    /// C7, C11: an `ssh` that never answers. The page says so by itself, and the
    /// settings are saved with a message.
    #[test]
    fn an_ssh_that_does_not_answer_stops_nothing() {
        let fixture = Fixture::script("OpenSSH_9.6p1", "exec sleep 60\n");
        let mut panel = Panel::new(Some(fixture.ssh()), TWO_TARGETS);
        panel.enter(Spot::Target(0));
        panel.enter(Spot::Effect);
        panel.until(|panel| panel.draft().ssh.effect.is_some());
        let page = panel.page().join("\n");
        assert!(page.contains("ssh did not answer in 5 seconds"), "{page}");
        panel.press(KeyCode::Esc);
        panel.enter(Spot::Field(Field::Host));
        panel.replace("first.lan");
        panel.press(KeyCode::Enter);
        panel.save();
        let name = panel.draft().revision.ssh.targets[0].name.clone();
        assert_eq!(
            panel.message(),
            format!("SSH options of {name} were not checked: ssh did not answer in 5 seconds")
        );
        assert!(panel.file().contains("host = \"first.lan\""));
    }

    /// The summary of what `ssh -G` prints, where its words need a translation.
    #[test]
    fn the_summary_puts_the_answer_of_ssh_in_words() {
        let values = |lines: &[(&str, &str)]| {
            let own = |(key, value): &(&str, &str)| (key.to_string(), value.to_string());
            summary(&lines.iter().map(own).collect::<Vec<_>>())
        };
        let find = |rows: &[(&str, String)], label: &str| {
            let row = rows.iter().find(|(other, _)| *other == label);
            row.unwrap().1.clone()
        };
        for (word, shown) in [
            ("true", "yes"),
            ("false", "no"),
            ("accept-new", "accept-new"),
        ] {
            let rows = values(&[("stricthostkeychecking", word)]);
            assert_eq!(find(&rows, "StrictHostKeyChecking"), shown);
            assert_eq!(find(&rows, "Jump host"), "none");
        }
        for (interval, count, shown) in [
            ("20", "3", "60 s (ServerAliveInterval 20 × 3)"),
            ("500", "10", "5,000 s (ServerAliveInterval 500 × 10)"),
            ("0", "3", "never (ServerAliveInterval 0)"),
            ("20", "0", "never (ServerAliveCountMax 0)"),
        ] {
            let rows = values(&[
                ("serveraliveinterval", interval),
                ("serveralivecountmax", count),
            ]);
            assert_eq!(find(&rows, "Drop a silent connection after"), shown);
        }
    }

    /// C11: a host of the ssh config gets its own options in ede under its name.
    #[test]
    fn a_host_of_the_ssh_config_becomes_a_target() {
        let fixture = Fixture::script("OpenSSH_9.6p1", "exit 0\n");
        fixture.user(HOSTS);
        let mut panel = Panel::new(Some(fixture.ssh()), "[[ssh.targets]]\nname = \"WEB1\"\n");
        panel.enter(Spot::Host(2));
        panel.press(KeyCode::Down);
        assert_eq!(panel.page()[2], " >Add ede options for this host<");
        panel.press(KeyCode::Enter);
        assert!(panel.title().contains("Targets › db-staging"));
        let host = Control::SettingsSsh(Spot::Field(Field::Host));
        assert_eq!(panel.app.focus, Some(host));
        panel.save();
        let expected =
            "[[ssh.targets]]\nname = \"WEB1\"\n\n[[ssh.targets]]\nname = \"db-staging\"\n";
        assert_eq!(panel.file(), expected);
        panel.press(KeyCode::Esc);
        let page = panel.page();
        assert!(
            page[3].contains("db-staging    · also in ssh config"),
            "{page:?}"
        );
        // ede can not have two names that differ only in case.
        panel.enter(Spot::Host(0));
        panel.click(Control::SettingsSsh(Spot::Adopt));
        assert_eq!(panel.message(), "WEB1 is already listed");
        assert_eq!(panel.draft().revision.ssh.targets.len(), 2);
    }

    /// C6: what `ssh` refuses is not saved, and is shown under its row.
    #[test]
    fn a_refused_option_is_shown_under_its_row_and_not_saved() {
        let Some(fixture) = Fixture::real() else {
            return;
        };
        let more = Slot {
            setting: 0,
            value: 0,
        };
        let cases = [
            (
                Spot::Option(more),
                "NoSuchKey",
                "nas › More options",
                "Bad configuration option: nosuchkey",
            ),
            (
                Spot::Field(Field::Option("Ciphers")),
                "",
                "Targets › nas ·",
                "Bad SSH2 cipher spec 'bad'",
            ),
            (
                Spot::Field(Field::Option("StrictHostKeyChecking")),
                "",
                "Targets › nas ·",
                "unsupported option \"bad\"",
            ),
        ];
        for (spot, key, title, message) in cases {
            let mut panel = Panel::new(Some(fixture.ssh()), TWO_TARGETS);
            panel.enter(Spot::Target(1));
            if key.is_empty() {
                panel.enter(spot);
            } else {
                panel.enter(Spot::More);
                panel.enter(Spot::AddOption);
                panel.text(key);
                panel.press(KeyCode::Tab);
            }
            panel.text("bad");
            panel.press(KeyCode::Enter);
            // From another section: the page with the row comes up by itself.
            let layout = panel.layout();
            panel.app.settings_section(Section::Editor, &layout);
            panel.save();
            assert_eq!(panel.file(), TWO_TARGETS);
            assert!(panel.title().contains(title), "{}", panel.title());
            assert!(panel.title().contains('*'), "{}", panel.title());
            assert_eq!(panel.app.focus, Some(Control::SettingsSsh(spot)));
            assert!(
                panel.is_red(&format!("ssh: {message}")),
                "{:?}",
                panel.page()
            );
            assert!(panel.message().starts_with("nas · "), "{}", panel.message());

            // Another row does not lose it, a change does.
            panel.press(KeyCode::Up);
            assert!(panel.is_red(&format!("ssh: {message}")));
            if key.is_empty() {
                panel.enter(spot);
                panel.replace("");
                panel.press(KeyCode::Enter);
            } else {
                panel.enter(spot);
                panel.press(KeyCode::Esc);
                panel.press(KeyCode::Delete);
                panel.click(Control::SettingsButton(Button::RowDelete));
            }
            panel.until(|panel| panel.app.settings.refusal.is_none());
            assert_eq!(panel.message(), "");
            assert!(!panel.page().join("\n").contains("ssh: "));
            panel.save();
            assert_eq!(panel.message(), "");
            assert!(!panel.title().contains('*'), "{}", panel.title());
        }

        // A Global option.
        let mut panel = Panel::new(Some(fixture.ssh()), "");
        panel.group(SshPage::Options);
        panel.enter(Spot::AddOption);
        panel.text("NoSuchKey");
        panel.press(KeyCode::Tab);
        panel.text("bad");
        panel.press(KeyCode::Enter);
        panel.group(SshPage::Connection);
        panel.save();
        assert!(panel.title().contains("SSH › Global Options"));
        assert!(panel.is_red("ssh: Bad configuration option: nosuchkey"));
        assert!(
            panel
                .message()
                .starts_with("Global Options · NoSuchKey: ssh: ")
        );
        assert_eq!(panel.file(), "");
    }

    /// C7: without an `ssh` that ede can use, every page says so, and Save works
    /// without a check.
    #[test]
    fn settings_are_saved_without_an_ssh_to_check_them() {
        let missing = "ssh was not found on this computer. Install OpenSSH to connect to servers.";
        let old = |found: &str| format!("OpenSSH 8.5 or newer is needed. Found: {found}");
        for (fixture, advice, problem) in [
            (
                Fixture::with("/none/ssh"),
                missing.to_owned(),
                "ssh was not found".to_owned(),
            ),
            (
                Fixture::script("OpenSSH_7.9p1", "exit 1\n"),
                old("OpenSSH_7.9p1"),
                old("OpenSSH_7.9p1"),
            ),
            (
                Fixture::script("OpenSSH_8.4p1", "exit 1\n"),
                old("OpenSSH_8.4p1"),
                old("OpenSSH_8.4p1"),
            ),
        ] {
            let mut panel = Panel::new(Some(fixture.ssh()), TWO_TARGETS);
            for page in SshPage::ALL {
                panel.group(page);
                assert_eq!(panel.page()[0], format!(" {advice}"));
            }
            panel.group(SshPage::Targets);
            panel.enter(Spot::Target(0));
            assert_eq!(panel.page()[0], format!(" {advice}"));
            panel.enter(Spot::Effect);
            panel.until(|panel| panel.draft().ssh.effect.is_some());
            assert!(panel.page().last().unwrap().contains(&problem));
            panel.press(KeyCode::Esc);
            panel.enter(Spot::Field(Field::Option("Ciphers")));
            panel.text("bad");
            panel.press(KeyCode::Enter);
            panel.save();
            assert_eq!(
                panel.message(),
                format!("SSH options were not checked: {problem}")
            );
            assert!(panel.file().contains("Ciphers = \"bad\""));

            // With Save and Exit the note is where the window has its messages.
            panel.enter(Spot::Field(Field::Option("Ciphers")));
            panel.replace("worse");
            panel.press(KeyCode::Enter);
            panel.command(Command::Cancel);
            panel.command(Command::Cancel);
            let layout = panel.layout();
            panel.app.settings_button(Button::Exit, &layout);
            let layout = panel.layout();
            panel.app.settings_button(Button::SaveAndExit, &layout);
            panel.until(|panel| panel.app.settings_ui.is_none());
            let status = panel.app.status.text();
            assert_eq!(status, format!("SSH options were not checked: {problem}"));
            assert!(panel.file().contains("Ciphers = \"worse\""));
        }
    }

    /// C8: nothing that Settings does changes the user's ssh config.
    #[test]
    fn the_ssh_config_stays_as_it_is() {
        let Some(fixture) = Fixture::real() else {
            return;
        };
        let ssh = fixture.home.join(".ssh");
        fixture.user("Include more\nHost web1\n  Port 2022\n");
        fs::write(ssh.join("more"), "Host nas\n  User other\n").unwrap();
        let state = || {
            use std::os::unix::fs::MetadataExt;
            let mut files: Vec<_> = fs::read_dir(&ssh)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            files.sort();
            let state = files.into_iter().map(|path| {
                let data = fs::metadata(&path).unwrap();
                let time = (
                    data.mtime(),
                    data.mtime_nsec(),
                    data.ctime(),
                    data.ctime_nsec(),
                );
                (
                    fs::read(&path).unwrap(),
                    data.mode(),
                    data.ino(),
                    time,
                    path,
                )
            });
            state.collect::<Vec<_>>()
        };
        for name in ["config", "more"] {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(ssh.join(name), fs::Permissions::from_mode(0o400)).unwrap();
        }
        let before = state();
        let mut panel = Panel::new(Some(fixture.ssh()), TWO_TARGETS);
        panel.enter(Spot::AddTarget);
        panel.text("new");
        panel.press(KeyCode::Enter);
        panel.save();
        panel.enter(Spot::Field(Field::Host));
        panel.text("new.lan");
        panel.press(KeyCode::Enter);
        panel.save();
        panel.enter(Spot::Effect);
        panel.until(|panel| panel.draft().ssh.effect.is_some());
        panel.keys(&[KeyCode::Esc, KeyCode::Esc]);
        panel.press(KeyCode::Delete);
        panel.click(Control::SettingsButton(Button::RowDelete));
        panel.save();
        let host = panel
            .draft()
            .ssh
            .hosts
            .iter()
            .position(|host| host.name == "web1");
        panel.enter(Spot::Host(host.unwrap()));
        panel.enter(Spot::Effect);
        panel.until(|panel| panel.draft().ssh.effect.is_some());
        assert_eq!(panel.page()[2], " Port                      2022");
        panel.press(KeyCode::Esc);
        panel.enter(Spot::Adopt);
        panel.save();
        assert!(panel.file().contains("name = \"web1\""), "{}", panel.file());
        assert_eq!(state(), before);
    }

    /// Save takes what is typed in an open field, and leaves the field open when it
    /// can not.
    #[test]
    fn save_takes_the_open_field_in() {
        let mut panel = Panel::new(None, TWO_TARGETS);
        panel.enter(Spot::Target(0));
        panel.enter(Spot::Field(Field::Port));
        panel.text("0");
        panel.save();
        assert_eq!(panel.app.focus, Some(Control::SettingsField));
        assert!(panel.is_red("Enter a whole number from 1 to 65,535"));
        assert_eq!(panel.file(), TWO_TARGETS);
        panel.replace("22");
        panel.save();
        assert!(panel.file().contains("port = 22\n"), "{}", panel.file());
        // The name of an option without its value.
        panel.group(SshPage::Options);
        panel.enter(Spot::AddOption);
        panel.text("Compression");
        panel.save();
        assert_eq!(panel.app.focus, Some(Control::SettingsField));
        assert!(panel.draft().dirty());
    }

    /// Discard and a reload keep the page that is open, also when the list of
    /// targets is another one then.
    #[test]
    fn a_page_stays_open_while_its_target_exists() {
        let mut panel = Panel::new(None, TWO_TARGETS);
        panel.enter(Spot::Target(1));
        panel.enter(Spot::More);
        let nas_only =
            "[[ssh.targets]]\nname = \"nas\"\n\n[ssh.targets.options]\nCompression = \"yes\"\n";
        fs::write(panel.config.path().join("config.toml"), nas_only).unwrap();
        panel.command(Command::ReloadSettings);
        panel.until(|panel| panel.draft().revision.ssh.targets.len() == 1);
        assert!(panel.title().contains("nas › More options"));
        assert_eq!(panel.page()[1], "[ - ] Compression               yes");
        // So does the cursor, on its option and on its target.
        panel.press(KeyCode::Down);
        let more = nas_only.to_owned() + "AddKeysToAgent = \"yes\"\n";
        let more = format!("[[ssh.targets]]\nname = \"first\"\n\n{more}");
        fs::write(panel.config.path().join("config.toml"), more).unwrap();
        panel.command(Command::ReloadSettings);
        panel.until(|panel| panel.draft().revision.ssh.targets.len() == 2);
        let Spot::Option(slot) = panel.draft().ssh.cursor else {
            panic!("no option");
        };
        let (_, options) = panel.draft().ssh_options();
        assert_eq!(options.unwrap().at(slot), Some(("Compression", "yes")));
        let focus = Control::SettingsSsh(Spot::Option(slot));
        assert_eq!(panel.app.focus, Some(focus));
        panel.keys(&[KeyCode::Esc, KeyCode::Esc]);
        fs::write(panel.config.path().join("config.toml"), nas_only).unwrap();
        panel.command(Command::ReloadSettings);
        panel.until(|panel| panel.draft().revision.ssh.targets.len() == 1);
        let nas = Control::SettingsSsh(Spot::Target(0));
        assert_eq!(panel.app.focus, Some(nas));
        panel.press(KeyCode::Enter);
        fs::write(panel.config.path().join("config.toml"), "").unwrap();
        panel.command(Command::ReloadSettings);
        panel.until(|panel| panel.draft().revision.ssh.targets.is_empty());
        assert!(panel.title().starts_with("Settings · SSH › Targets · "));
        assert_eq!(panel.app.focus, Some(Control::SettingsSsh(Spot::AddTarget)));

        // A target that was never saved goes with Discard, and its page with it.
        panel.enter(Spot::AddTarget);
        panel.text("new");
        panel.press(KeyCode::Enter);
        let layout = panel.layout();
        panel.app.settings_button(Button::Discard, &layout);
        let layout = panel.layout();
        panel.app.settings_button(Button::Discard, &layout);
        assert!(panel.title().starts_with("Settings · SSH › Targets · "));
        assert!(!panel.draft().dirty());
    }

    /// New hosts of the ssh config do not put the cursor or the open page on
    /// another host.
    #[test]
    fn hosts_that_come_in_keep_the_cursor_on_its_host() {
        let host = |name: &str| Host {
            name: name.into(),
            host: None,
            port: None,
            user: None,
        };
        let mut pane = Pane::new();
        pane.take_hosts(vec![host("a"), host("b")]);
        pane.cursor = Spot::Host(1);
        pane.take_hosts(vec![host("new"), host("a"), host("b")]);
        assert_eq!(pane.cursor, Spot::Host(2));
        pane.open(View::Effect(Of::Host(2)), Spot::Value(3));
        pane.take_hosts(vec![host("b"), host("a")]);
        assert_eq!(pane.view, View::Effect(Of::Host(0)));
        assert_eq!(pane.cursor, Spot::Value(3));
        pane.take_hosts(vec![host("a")]);
        assert_eq!((pane.view, pane.cursor), (View::Targets, Spot::AddTarget));
    }

    /// A click that is being made while other hosts come in opens none of them,
    /// also when there are as many as before. One on a button is not lost.
    #[test]
    fn hosts_that_come_in_do_not_take_a_click() {
        let Some(fixture) = Fixture::real() else {
            return;
        };
        fixture.user("Host a\nHost b\n");
        let mut panel = Panel::new(Some(fixture.ssh()), "");
        let host = Control::SettingsSsh(Spot::Host(0));
        for (text, control, opens) in [
            ("Host b\nHost a\n", host, false),
            ("Host b\nHost a\n", host, true),
        ] {
            fixture.user(text);
            let area = panel.layout().target_area(control).unwrap();
            let place = (area.x + 1, area.y);
            panel.mouse(MouseEventKind::Down(MouseButton::Left), place);
            panel.app.settings_ui.as_deref_mut().unwrap().ssh.stale = true;
            panel.until(|panel| {
                let pane = &panel.draft().ssh;
                !pane.stale && pane.asked.computer.is_none()
            });
            panel.mouse(MouseEventKind::Up(MouseButton::Left), place);
            assert_eq!(panel.draft().ssh.view == View::Host(0), opens);
        }
    }

    /// The rows are placed anew when a text above them can take another number of
    /// lines, and not for one that has a line in any window.
    #[test]
    fn a_text_moves_the_rows_when_it_can_take_more_lines() {
        let mut panel = Panel::new(None, TWO_TARGETS);
        let mut places = |problem: &str| {
            let draft = panel.app.settings_ui.as_deref_mut().unwrap();
            draft.ssh.problem = Some(problem.into());
            draft.ssh_places()
        };
        assert_eq!(places("Short"), places("Another"));
        let long = "A text that does not fit in one line of a small window";
        assert_ne!(places("Short"), places(long));
        assert_ne!(places(long), places(&long.repeat(2)));
    }

    /// Home and End reach the ends of a list, however long it is.
    #[test]
    fn home_and_end_go_all_the_way() {
        let mut panel = Panel::new(None, TWO_TARGETS);
        let hosts = (0..1_000).map(|index| Host {
            name: format!("host{index}"),
            host: None,
            port: None,
            user: None,
        });
        let draft = panel.app.settings_ui.as_deref_mut().unwrap();
        draft.ssh.take_hosts(hosts.collect());
        draft.settle_ssh(0);
        for (key, spot) in [
            (KeyCode::End, Spot::Host(999)),
            (KeyCode::Home, Spot::AddTarget),
            (KeyCode::End, Spot::Host(999)),
        ] {
            panel.press(key);
            assert_eq!(panel.app.focus, Some(Control::SettingsSsh(spot)));
        }
    }

    /// C11: Tab goes from the row with the cursor to the footer and the sidebar,
    /// and a page above is one Escape away.
    #[test]
    fn tab_visits_the_row_the_buttons_and_the_sidebar() {
        let mut panel = Panel::new(None, TWO_TARGETS);
        panel.press(KeyCode::Down);
        let button = Control::SettingsButton;
        let expected = [
            button(Button::Save),
            button(Button::Discard),
            button(Button::Exit),
            button(Button::Reload),
            button(Button::Restore),
            Control::SettingsSection(Section::Ssh),
            Control::SettingsGroup(Group::Ssh(SshPage::Targets)),
            Control::SettingsSshRemove(Spot::Target(0)),
            Control::SettingsSsh(Spot::Target(0)),
        ];
        for control in expected {
            panel.press(KeyCode::Tab);
            assert_eq!(panel.app.focus, Some(control));
        }
        // From the text to its `[ - ]`, and on to the sidebar; from there back.
        panel.keys(&[KeyCode::Left, KeyCode::Left]);
        let group = Control::SettingsGroup(Group::Ssh(SshPage::Targets));
        assert_eq!(panel.app.focus, Some(group));
        panel.press(KeyCode::Right);
        let remove = Control::SettingsSshRemove(Spot::Target(0));
        assert_eq!(panel.app.focus, Some(remove));
        panel.keys(&[KeyCode::Right, KeyCode::Enter]);
        panel.press(KeyCode::Left);
        let row = Control::SettingsSsh(Spot::Target(0));
        assert_eq!(panel.app.focus, Some(row), "one level up");
        // A click on the page or the section in the sidebar goes to its top.
        for control in [group, Control::SettingsSection(Section::Ssh)] {
            panel.enter(Spot::Target(0));
            panel.enter(Spot::More);
            panel.click(control);
            assert!(panel.title().starts_with("Settings · SSH › Targets · "));
            panel.app.focus = Some(panel.draft().focus());
        }
    }

    /// Every row can be used with the mouse. The second click of a double-click is
    /// not one for the page that the first one opened.
    #[test]
    fn the_mouse_opens_edits_and_leaves() {
        let mut panel = Panel::new(None, TWO_TARGETS);
        let row = Control::SettingsSsh(Spot::Target(1));
        let place = panel.layout().target_area(row).unwrap();
        panel.click_at(place.x + 2, place.y);
        assert!(panel.title().contains("Targets › nas"));
        panel.click_at(place.x + 2, place.y);
        assert_eq!(panel.draft().page, Page::List, "no field was opened");
        panel.app.last_press = None;
        panel.click(Control::SettingsSsh(Spot::Field(Field::User)));
        assert_eq!(panel.draft().field, "admin");
        // Another row waits until this one is done.
        panel.app.last_press = None;
        panel.click(Control::SettingsSsh(Spot::Field(Field::Host)));
        assert_eq!(panel.app.focus, Some(Control::SettingsField));
        assert_eq!(panel.draft().field, "admin");
        panel.text("x");
        panel.click(Control::SettingsButton(Button::RowSave));
        assert_eq!(
            panel.draft().revision.ssh.targets[1].user.as_deref(),
            Some("adminx")
        );
        panel.app.last_press = None;
        panel.click(Control::SettingsButton(Button::Back));
        panel.app.last_press = None;
        panel.click(Control::SettingsSshRemove(Spot::Target(1)));
        panel.app.last_press = None;
        panel.click(Control::SettingsButton(Button::RowCancel));
        assert_eq!(panel.draft().revision.ssh.targets.len(), 2);
    }

    /// C11: a pane of the usual width has the buttons of a field below it, and an
    /// error below those.
    #[test]
    fn a_field_without_room_for_its_buttons_has_them_below() {
        let mut panel = Panel::new(None, TWO_TARGETS);
        panel.area = USUAL_AREA;
        panel.enter(Spot::Target(0));
        panel.enter(Spot::Field(Field::Host));
        panel.replace("no host");
        panel.press(KeyCode::Enter);
        let page = panel.page();
        assert!(
            page[2].starts_with(">Host") && page[2].ends_with("no host"),
            "{page:#?}"
        );
        assert!(
            page[3].trim_start().starts_with("[Save] [Cancel]"),
            "{page:#?}"
        );
        assert!(page[4].starts_with(" A host "), "{page:#?}");
        // At the smallest size the field and its buttons are still there.
        for area in [SMALL_AREA, Rect::new(0, 0, 64, 10), Rect::new(0, 0, 100, 9)] {
            panel.area = area;
            let layout = panel.layout();
            for control in [
                Control::SettingsField,
                Control::SettingsButton(Button::RowSave),
                Control::SettingsButton(Button::RowCancel),
            ] {
                let area = layout.target_area(control);
                assert!(area.is_some_and(|area| area.width > 5), "{control:?}");
            }
            panel.screen();
        }
        panel.press(KeyCode::Esc);
        panel.press(KeyCode::Esc);
        panel.group(SshPage::Options);
        panel.enter(Spot::AddOption);
        for control in [Control::SettingsField, Control::SettingsSshCell] {
            let area = panel.layout().target_area(control).unwrap();
            assert!(area.width > 10, "{control:?}: {area:?}");
        }
    }

    /// Without a settings file that ede may write, the pages can be looked at only.
    #[test]
    fn a_read_only_session_shows_the_pages() {
        let mut panel = Panel::new(None, TWO_TARGETS);
        panel.app.close_settings();
        panel.app.config_location = Location::discover(true);
        panel.show();
        let page = panel.page();
        assert!(!page.join("\n").contains("[ + ]"), "{page:?}");
        assert!(page[1].starts_with("      buildbox"), "{page:?}");
        panel.press(KeyCode::Enter);
        assert!(panel.title().contains("Targets › buildbox"));
        panel.keys(&[KeyCode::Down, KeyCode::Enter]);
        assert_eq!(panel.draft().page, Page::List);
        panel.keys(&[KeyCode::Delete, KeyCode::Esc, KeyCode::Delete]);
        assert_eq!(panel.draft().page, Page::List);
        for area in [WIDE_AREA, USUAL_AREA, SMALL_AREA] {
            panel.area = area;
            for page in SshPage::ALL {
                panel.group(page);
                panel.screen();
            }
            panel.group(SshPage::Targets);
            panel.enter(Spot::Target(0));
            panel.enter(Spot::More);
            assert!(panel.page().join("\n").contains("No options"));
            let back = Control::SettingsButton(Button::Back);
            assert_eq!(panel.app.focus, Some(back));
            panel.press(KeyCode::Enter);
            assert!(panel.title().contains("buildbox"), "{}", panel.title());
        }
    }

    /// Lines break between words, and in a word that is longer than a line.
    #[test]
    fn texts_are_wrapped_to_the_width() {
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("a abcdefgh b", 4), ["a", "abcd", "efgh", "b"]);
        assert_eq!(wrap("日本語", 4), ["日本", "語"]);
        assert_eq!(wrap("", 4), [""]);
    }
}
