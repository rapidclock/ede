//! The SSH pages of Settings: what they list, what the keys and the pointer do
//! there, and what an edit changes in the draft.
//!
//! The three pages in the sidebar are lists of rows of different kinds, and
//! some rows open a page of their own: a target, its further options, and the
//! values that `ssh` would use for it. A [`View`] is one such page, a [`Spot`]
//! a row that the cursor can be on, and a [`Row`] a line on the screen. How the
//! rows are laid out and drawn is in `crate::ui::ssh`.
//!
//! What needs `ssh` or a file of the user is asked on a thread of its own:
//! the hosts of the ssh config, whether there is an `ssh` that ede can use, and
//! the values in effect. [`AppState::poll_ssh`] takes the answers in.

use super::{Button, Control, Draft, Group, LayoutSnapshot, Operation, Page, Section};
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

    fn name<'a>(&'a self, of: Of, revision: &'a Revision) -> Option<&'a str> {
        match of {
            Of::Target(index) => revision.ssh.targets.get(index).map(|target| &*target.name),
            Of::Host(index) => self.hosts.get(index).map(|host| &*host.name),
        }
    }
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
    fn ssh_spots(&self) -> Vec<Spot> {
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
        rows.extend(self.ssh.problem.clone().map(Row::Problem));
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

    /// The first line that is shown of `rows` when `height` lines fit, so that
    /// the row with the cursor is visible with all that belongs to it.
    pub(crate) fn ssh_start(&self, rows: &[Row], height: u16) -> usize {
        let cursor = Row::Spot(self.ssh.cursor);
        let at = rows.iter().position(|row| *row == cursor).unwrap_or(0);
        let after = rows.get(at + 1..).unwrap_or_default();
        let more = if after.iter().any(|row| matches!(row, Row::Spot(_))) {
            let belongs = |row: &&Row| matches!(row, Row::Buttons | Row::Error(_));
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
                let mut text = target.address();
                if self.ssh.hosts.iter().any(|host| host.name == target.name) {
                    if !text.is_empty() {
                        text.push(' ');
                    }
                    text.push_str("· also in ssh config");
                }
                set(&target.name, &text)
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
            return;
        };
        if draft.section() != Section::Ssh {
            return;
        }
        let focus = draft.focus();
        let before = draft.ssh_places();
        if draft.ssh.poll(self.ssh.as_ref(), &draft.revision) {
            // A click that is being made ends on the layout it began on, or
            // does nothing. It must not get lost to a line of text.
            if draft.ssh_places() != before {
                draft.settle_ssh(0);
            }
            // The focus was on the row with the cursor, or on Back because
            // there was no row yet.
            if self.focus == Some(focus) && draft.page == Page::List {
                self.focus = Some(draft.focus());
            }
            self.dirty = true;
        }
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
mod tests;
