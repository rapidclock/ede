//! Pinned tabs and groups of the sessions this window visits.
//!
//! The catalog owns where a tab sits. A window follows it by changing its
//! cached rows and the order of its tab list, and by nothing else: a tab that
//! is pinned or grouped elsewhere keeps its document, caret, history and any
//! work under way here. Which groups are collapsed is the window's own state,
//! which the catalog only remembers for the next window.

use super::*;
use crate::{
    editor::session::GroupSummary,
    recovery::catalog::{
        Group,
        groups::DisplayOrder,
        registry::{PlaceBatch, PlaceTab, PlaceTo, PlacementError, Section},
    },
};

/// How long after a change the collapsed groups are saved.
const SAVE_DELAY: Duration = Duration::from_secs(1);

/// A change to pins or groups that the user asked for. The status row reports
/// what was done or why it was refused. A `gate` is set by a pane or dialog that
/// waits for [`Event::Placed`].
#[derive(Clone, Debug)]
pub(crate) enum PlacementRequest {
    /// Pin the tab, or unpin it when it is pinned.
    TogglePin(TabId),
    /// Put tabs somewhere else, each from where the user saw it.
    Place {
        session: Id,
        tabs: Vec<(TabId, Placement)>,
        to: PlaceTo,
        gate: Option<Arc<RequestGate>>,
    },
    /// Unpin or ungroup every tab of a section.
    Dissolve {
        session: Id,
        section: Section,
        gate: Option<Arc<RequestGate>>,
    },
    RenameGroup {
        session: Id,
        id: Id,
        /// The name the user started from.
        expected_name: String,
        name: String,
        gate: Option<Arc<RequestGate>>,
    },
}

impl PlacementRequest {
    /// Memory the request holds besides itself, for the action queue's limit.
    pub(in crate::editor) fn bytes(&self) -> usize {
        match self {
            Self::Place { tabs, to, .. } => {
                let name = match to {
                    PlaceTo::NewGroup { name, .. } => name.capacity(),
                    _ => 0,
                };
                name + tabs.capacity() * size_of::<(TabId, Placement)>()
            }
            Self::RenameGroup {
                expected_name,
                name,
                ..
            } => expected_name.capacity() + name.capacity(),
            Self::TogglePin(_) | Self::Dissolve { .. } => 0,
        }
    }

    /// The gate of the pane or dialog that waits for the answer, if any does.
    pub(crate) fn gate(&self) -> Option<&Arc<RequestGate>> {
        match self {
            Self::Place { gate, .. }
            | Self::Dissolve { gate, .. }
            | Self::RenameGroup { gate, .. } => gate.as_ref(),
            Self::TogglePin(_) => None,
        }
    }
}

/// Why the change that a pane or dialog waits for was not made. It stays open,
/// and the text is shown.
#[derive(Clone, Debug)]
pub(crate) enum NotPlaced {
    /// Another group or name can still be chosen.
    Refused(PlacementError),
    /// A failure, after which the user can try again.
    Failed(String),
}

impl NotPlaced {
    /// The answer for a dialog, or `None` for a refusal that closes it because
    /// the tabs or the group are not where the dialog shows them.
    fn new(error: &io::Error) -> Option<Self> {
        match PlacementError::of(error) {
            None => Some(Self::Failed(error.to_string())),
            Some(
                refusal @ (PlacementError::TargetGone
                | PlacementError::Renamed
                | PlacementError::Name(_)),
            ) => Some(Self::Refused(refusal.clone())),
            Some(_) => None,
        }
    }
}

impl std::fmt::Display for NotPlaced {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(refusal) => refusal.fmt(f),
            Self::Failed(text) => f.write_str(text),
        }
    }
}

/// The groups of one session as this window shows them, kept for as long as
/// the window runs.
#[derive(Default)]
pub(super) struct SessionGroups {
    /// In display order. Each `collapsed` is this window's own state; the
    /// other fields follow the catalog.
    groups: Vec<Group>,
    /// Each group's saved collapsed flag when this window first saw it or
    /// last wrote it. A flag another window has written since is not taken
    /// over, so a window that changes nothing also overwrites nothing.
    saved: HashMap<Id, bool>,
    /// When to save the collapsed groups, after a change.
    due: Option<Instant>,
}

impl SessionGroups {
    /// Follow the catalog. A group seen for the first time starts out as it
    /// was saved, and a deleted one is forgotten. A group that left the session
    /// and came back counts as created again, so it is not the one seen before.
    fn adopt(&mut self, groups: &[Group]) {
        let own = std::mem::take(&mut self.groups);
        self.saved
            .retain(|id, _| groups.iter().any(|group| group.id == *id));
        self.groups = groups.to_vec();
        for group in &mut self.groups {
            let same = |own: &&Group| (own.id, own.created) == (group.id, group.created);
            match own.iter().find(same) {
                Some(own) => group.collapsed = own.collapsed,
                None => {
                    self.saved.insert(group.id, group.collapsed);
                }
            }
        }
    }

    /// Collapse or expand a group. Returns whether the session has it.
    pub(super) fn collapse(&mut self, id: Id, collapsed: bool) -> bool {
        let Some(group) = self.groups.iter_mut().find(|group| group.id == id) else {
            return false;
        };
        if group.collapsed != collapsed {
            group.collapsed = collapsed;
            self.due = Some(Instant::now() + SAVE_DELAY);
        }
        true
    }

    /// Whether a group is collapsed in this window, once it is known here.
    pub(super) fn collapsed(&self, id: Id) -> Option<bool> {
        let group = self.groups.iter().find(|group| group.id == id)?;
        Some(group.collapsed)
    }

    pub(super) fn is_collapsed(&self, id: Id) -> bool {
        self.collapsed(id) == Some(true)
    }

    /// Every group's collapsed flag, when any is not saved.
    fn unsaved(&self) -> Option<Vec<(Id, bool)>> {
        let flags = self.groups.iter().map(|group| (group.id, group.collapsed));
        flags
            .clone()
            .any(|(id, collapsed)| self.saved.get(&id) != Some(&collapsed))
            .then(|| flags.collect())
    }
}

/// The tabs of a session in the window's order, each with the placement its
/// row had, if it had a row.
type Standing = Vec<(TabId, Option<Placement>)>;

impl Coordinator {
    /// Change pins or groups for the user, and report the outcome as a notice or
    /// to the pane or dialog that waits for it. When none does, a storage failure
    /// is an error.
    ///
    /// Pins and groups belong to the session. Said by the tab that is shown, the
    /// outcome would go with that tab's next message, or stay for good.
    pub(in crate::editor) fn change_placement(
        &mut self,
        request: PlacementRequest,
    ) -> Result<(), Error> {
        let gate = request.gate().cloned();
        if gate.as_ref().is_some_and(|gate| !gate.admit()) {
            return Ok(());
        }
        let answer = |local: &Self, result| {
            if let Some(gate) = &gate {
                local.event(Event::Placed(gate.clone(), result));
            }
        };
        let Some(session) = self.session_scope() else {
            self.event(Event::Notice(NEEDS_SESSION.into()));
            answer(self, Ok(()));
            return Ok(());
        };
        let result = self
            .placement_change(session, request)
            .and_then(|(change, report)| {
                let published = self.publish_placement(session, change)?;
                let mut text = report.text(&published.groups, published.created);
                if let Some(error) = published.unconfirmed {
                    text = unconfirmed_text(&text, &error);
                }
                Ok(text)
            });
        let error = match result {
            Ok(text) => {
                self.event(Event::Notice(text));
                answer(self, Ok(()));
                return Ok(());
            }
            Err(error) => error,
        };
        let refused = PlacementError::of(&error).is_some();
        if refused && let Some(shared) = &mut self.shared {
            // The refusal may be news to this window: catch up now.
            shared.refresh_after_publication();
        }
        let reason = NotPlaced::new(&error).filter(|_| gate.is_some());
        if let Some(reason) = reason {
            answer(self, Err(reason));
        } else if refused {
            self.event(Event::Notice(error.to_string()));
            answer(self, Ok(()));
        } else {
            return Err(error.into());
        }
        Ok(())
    }

    /// The catalog change for a request about the viewed session, and what to
    /// report once it is made.
    fn placement_change(
        &self,
        viewed: Id,
        request: PlacementRequest,
    ) -> io::Result<(Change, Report)> {
        let current = |session: Id| {
            if session == viewed {
                Ok(())
            } else {
                Err(io::Error::from(PlacementError::Changed))
            }
        };
        match request {
            PlacementRequest::TogglePin(tab) => {
                let from = self.placed_row(viewed, tab)?.placement;
                let to = if from == Placement::Pinned {
                    PlaceTo::Ungrouped
                } else {
                    PlaceTo::Pinned
                };
                self.place_change(viewed, &[(tab, from)], to)
            }
            PlacementRequest::Place {
                session, tabs, to, ..
            } => {
                current(session)?;
                self.place_change(viewed, &tabs, to)
            }
            PlacementRequest::Dissolve {
                session, section, ..
            } => {
                current(session)?;
                let report = match section {
                    Section::Pinned => {
                        let pinned = self.tabs.iter().filter(|tab| {
                            tab.scope == Some(viewed)
                                && tab
                                    .shared
                                    .as_ref()
                                    .is_some_and(|tab| tab.row.placement == Placement::Pinned)
                        });
                        Report::Unpinned(tabs_text(pinned.map(|tab| &*tab.label)))
                    }
                    Section::Group(id) => Report::Dissolved(self.group_name(viewed, id)),
                };
                Ok((Change::Dissolve { session, section }, report))
            }
            PlacementRequest::RenameGroup {
                session,
                id,
                expected_name,
                name,
                ..
            } => {
                current(session)?;
                let report = Report::Renamed(expected_name.clone(), id);
                let change = Change::RenameGroup {
                    session,
                    id,
                    expected_name,
                    name,
                };
                Ok((change, report))
            }
        }
    }

    fn place_change(
        &self,
        session: Id,
        tabs: &[(TabId, Placement)],
        to: PlaceTo,
    ) -> io::Result<(Change, Report)> {
        let mut batch = Vec::with_capacity(tabs.len());
        for &(tab, from) in tabs {
            let row = self.placed_row(session, tab)?;
            let entry = self.tabs.with_id(tab);
            batch.push(PlaceTab {
                at: TabAuthority::from(row),
                from,
                name: entry.map_or_else(String::new, |entry| entry.label.to_string()),
            });
        }
        // Tabs that are in the target group already are not reported.
        let moving = batch
            .iter()
            .filter(|tab| !matches!((&to, tab.from), (PlaceTo::Group(to), Placement::Group(from)) if *to == from));
        let text = tabs_text(moving.map(|tab| tab.name.as_str()));
        let report = match &to {
            PlaceTo::Pinned => Report::Pinned(text),
            PlaceTo::Group(id) => Report::Added(text, *id),
            PlaceTo::NewGroup { .. } => Report::Created(text),
            PlaceTo::Ungrouped if tabs.iter().all(|(_, from)| *from == Placement::Pinned) => {
                Report::Unpinned(text)
            }
            PlaceTo::Ungrouped => match tabs {
                [(_, Placement::Group(id))] => Report::Removed(text, self.group_name(session, *id)),
                _ => Report::Ungrouped(text),
            },
        };
        let batch = PlaceBatch {
            session,
            tabs: batch,
            to,
        };
        Ok((Change::Place(batch), report))
    }

    /// The catalog row of a tab of the viewed session.
    fn placed_row(&self, session: Id, tab: TabId) -> io::Result<&CatalogTab> {
        let entry = self
            .tabs
            .with_id(tab)
            .filter(|entry| entry.scope == Some(session))
            .ok_or(PlacementError::Changed)?;
        // A saved-version comparison is private to this window, and a new
        // tab's row may not be committed yet.
        let attached = entry.shared.as_ref().ok_or(PlacementError::Private)?;
        Ok(&attached.row)
    }

    pub(super) fn group_name(&self, session: Id, id: Id) -> String {
        self.shared
            .as_ref()
            .and_then(|shared| shared.groups.get(&session))
            .and_then(|groups| groups.groups.iter().find(|group| group.id == id))
            .map_or_else(String::new, |group| group.name.clone())
    }

    /// Publish a change and show its result at once, without waiting for the
    /// next observation.
    fn publish_placement(&mut self, session: Id, change: Change) -> io::Result<Published> {
        let shared = self.shared.as_mut().expect("a session has a profile");
        let (mut published, view) = shared.profile.call(move |registry| {
            let request = Id::fresh()?;
            let (_, unconfirmed) = transact_made(registry, request, change)?;
            // The change is made, or only the disk's confirmation is open. If
            // it cannot be read back now, the next observation shows what came
            // of it. Reading it confirms it on disk, too.
            let view = registry.snapshot(Some(session), None).ok().flatten();
            let published = Published {
                groups: Vec::new(),
                created: registry.published_group(request).ok(),
                unconfirmed: unconfirmed.filter(|_| view.is_none()),
            };
            Ok((published, view))
        })?;
        shared.refresh_after_publication();
        if let Some(view) = view {
            self.follow_placement(session, &view);
            published.groups = view.groups;
        }
        Ok(published)
    }

    /// Show the pins, groups and order of a catalog view that was just read,
    /// without waiting for the next observation.
    fn follow_placement(&mut self, session: Id, view: &CatalogView) {
        let standing = self.standing(session, &[]);
        let rows: HashMap<Id, &CatalogTab> = view.tabs.iter().map(|row| (row.id, row)).collect();
        for attached in self.tabs.iter_mut().filter_map(|tab| tab.shared.as_mut()) {
            if let Some(row) = rows.get(&attached.row.id) {
                attached.adopt_placement(row);
            }
        }
        self.adopt_groups(session, &view.groups);
        self.arrange(session, &standing);
    }

    /// Take over a row that this window has just published for a tab, and put
    /// the tab in its place. Another window may have pinned or grouped it since
    /// the last observation, and sections stay in one piece on the screen.
    pub(super) fn adopt_own_row(&mut self, tab: TabId, adopt: impl FnOnce(&mut AttachedTab)) {
        let Some(entry) = self.tabs.with_id(tab) else {
            return;
        };
        let session = entry.scope;
        let standing = session.map(|session| self.standing(session, &[]));
        let entry = self.tabs.with_id_mut(tab);
        let Some(attached) = entry.and_then(|entry| entry.shared.as_mut()) else {
            return;
        };
        adopt(attached);
        if let Some((session, standing)) = session.zip(standing) {
            self.arrange(session, &standing);
        }
    }

    /// The same for a row whose tab stays as it is.
    pub(in crate::editor) fn adopt_row(&mut self, tab: TabId, row: CatalogTab) {
        self.adopt_own_row(tab, |attached| attached.row = row);
    }

    /// Guard the close of a tab that is closed because it sits in `section`.
    ///
    /// The catalog is read at the tab's turn, since another window may have
    /// placed the tab elsewhere after the batch began. The section stays part
    /// of the close until it is decided. `beside` is the tab to show when `tab`
    /// is the active one and is closed.
    pub(in crate::editor) fn guard_in_section(
        &mut self,
        tab: TabId,
        section: Placement,
        beside: Option<TabId>,
    ) -> Result<(), Error> {
        // A comparison has no row, so no other window can place it.
        let row = self
            .tabs
            .with_id(tab)
            .and_then(|entry| entry.shared.as_ref())
            .map(|attached| attached.row.id);
        if let Some(row) = row
            && let Some(session) = self.session_scope()
        {
            let shared = self.shared.as_mut().expect("a session has a profile");
            let view = shared
                .profile
                .call(move |registry| registry.snapshot(Some(session), None))?;
            // An observation already under way may be older than this one.
            shared.refresh_after_publication();
            if let Some(view) = view {
                self.follow_placement(session, &view);
                let now = view.tabs.iter().find(|tab| tab.id == row);
                if now.is_none_or(|tab| tab.placement != section) {
                    self.capture_shared_close(None)?;
                    self.event(Event::CloseSkipped(self.active_sequence, tab));
                    return Ok(());
                }
            }
        }
        self.guard(After::Close(tab))?;
        self.close_beside = beside;
        if let Some(guard) = self
            .shared
            .as_mut()
            .and_then(|shared| shared.close_guard.as_mut())
        {
            guard.section = Some(section);
        }
        Ok(())
    }

    /// Where the catalog has the tab, or `None` for a tab without a row.
    pub(super) fn row_placement(&self, id: TabId) -> Option<Placement> {
        let entry = self.tabs.with_id(id)?;
        Some(entry.shared.as_ref()?.row.placement)
    }

    pub(super) fn adopt_groups(&mut self, session: Id, groups: &[Group]) {
        if let Some(shared) = &mut self.shared {
            shared.groups.entry(session).or_default().adopt(groups);
        }
    }

    /// Where the session's tabs stand, before their rows change. `staged` tabs
    /// were only just admitted, so they do not stand anywhere yet.
    pub(super) fn standing(&self, session: Id, staged: &[TabId]) -> Standing {
        let staged: HashSet<_> = staged.iter().collect();
        self.tabs
            .iter()
            .filter(|tab| tab.scope == Some(session) && !staged.contains(&tab.id))
            .map(|tab| (tab.id, tab.shared.as_ref().map(|tab| tab.row.placement)))
            .collect()
    }

    /// Put the session's tabs in display order after their rows changed.
    /// Tabs of other sessions keep their positions in the list.
    pub(super) fn arrange(&mut self, session: Id, before: &Standing) {
        let positions: Vec<usize> = (0..self.tabs.len())
            .filter(|index| self.tabs[*index].scope == Some(session))
            .collect();
        let now: Vec<_> = positions
            .iter()
            .map(|index| {
                let tab = &self.tabs[*index];
                let row = tab.shared.as_ref().map(|tab| &tab.row);
                (tab.id, row.map(|row| (row.placement, row.order)))
            })
            .collect();
        let groups = self
            .shared
            .as_ref()
            .and_then(|shared| shared.groups.get(&session))
            .map_or(&[][..], |groups| &groups.groups);
        let sequence = display_sequence(before, &now, &DisplayOrder::new(groups));
        let ids = now.iter().map(|(id, _)| *id);
        let mut places: HashMap<TabId, usize> = ids.zip(positions.iter().copied()).collect();
        for (&to, id) in positions.iter().zip(&sequence) {
            let from = places[id];
            if from != to {
                places.insert(self.tabs[to].id, from);
                self.tabs.swap(to, from);
            }
        }
        // A search across tabs reports them in the order they had.
        let old: HashSet<_> = before.iter().map(|(id, _)| id).collect();
        let kept = before.iter().map(|(id, _)| id);
        let kept = kept.filter(|id| places.contains_key(id));
        if !kept.eq(sequence.iter().filter(|id| old.contains(id))) {
            self.search.invalidate_documents();
        }
    }

    /// A tab's placement as the screen shows it. A group this window has not
    /// read yet does not count.
    pub(in crate::editor) fn shown_placement(
        &self,
        tab: &crate::editor::session::Tab,
    ) -> Placement {
        let placement = tab
            .shared
            .as_ref()
            .map_or(Placement::Ungrouped, |tab| tab.row.placement);
        match placement {
            Placement::Group(id) if !self.viewed_groups().iter().any(|group| group.id == id) => {
                Placement::Ungrouped
            }
            placement => placement,
        }
    }

    /// The viewed session's groups in display order. One that has no tab here
    /// is about to be deleted or filled, and is left out.
    pub(in crate::editor) fn summarize_groups(&self) -> Vec<GroupSummary> {
        let groups = self.viewed_groups();
        if groups.is_empty() {
            return Vec::new();
        }
        let scope = self.session_scope();
        let mut counts: HashMap<Id, usize> = HashMap::new();
        for tab in self.tabs.iter().filter(|tab| tab.scope == scope) {
            if let Some(Placement::Group(group)) = tab.shared.as_ref().map(|tab| tab.row.placement)
            {
                *counts.entry(group).or_default() += 1;
            }
        }
        groups
            .iter()
            .filter_map(|group| {
                let tabs = counts.get(&group.id).copied().unwrap_or_default();
                (tabs > 0).then(|| GroupSummary {
                    id: group.id,
                    name: group.name.as_str().into(),
                    color: group.color,
                    tabs,
                    collapsed: group.collapsed,
                })
            })
            .collect()
    }

    fn viewed_groups(&self) -> &[Group] {
        self.shared
            .as_ref()
            .and_then(|shared| {
                let session = shared.selected.as_ref()?;
                Some(shared.groups.get(&session.id)?.groups.as_slice())
            })
            .unwrap_or_default()
    }

    /// Save collapsed groups whose delay has passed.
    pub(super) fn poll_collapsed(&mut self) {
        let Some(shared) = &self.shared else {
            return;
        };
        let now = Instant::now();
        let due: Vec<Id> = shared
            .groups
            .iter()
            .filter(|(_, groups)| groups.due.is_some_and(|due| due <= now))
            .map(|(id, _)| *id)
            .collect();
        for session in due {
            self.save_collapsed(session);
        }
    }

    /// Save collapsed groups of every session this window has visited.
    pub(super) fn save_all_collapsed(&mut self) {
        let sessions: Vec<Id> = self
            .shared
            .iter()
            .flat_map(|shared| shared.groups.keys().copied())
            .collect();
        for session in sessions {
            self.save_collapsed(session);
        }
    }

    /// Save which groups of the session are collapsed, if this window has
    /// changed any.
    ///
    /// A failure never holds up what the user is doing. While the registry is
    /// busy it is asked again after each delay. Any other failure is reported,
    /// and the state stays unsaved until the next change, or until the window
    /// leaves the session or quits. A state that the catalog holds without the
    /// disk's confirmation counts as saved.
    pub(super) fn save_collapsed(&mut self, session: Id) {
        let Some(shared) = &mut self.shared else {
            return;
        };
        let Some(groups) = shared.groups.get_mut(&session) else {
            return;
        };
        groups.due = None;
        let Some(collapsed) = groups.unsaved() else {
            return;
        };
        let flags = collapsed.clone();
        let change = Change::GroupView { session, collapsed };
        match shared
            .profile
            .call(move |registry| transact_made(registry, Id::fresh()?, change))
        {
            Ok(_) => groups.saved = flags.into_iter().collect(),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                groups.due = Some(Instant::now() + SAVE_DELAY);
            }
            // The session was closed, and its groups with it.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                shared.groups.remove(&session);
            }
            Err(error) => self.event(Event::Notice(format!(
                "Collapsed groups were not saved: {error}"
            ))),
        }
    }
}

/// What a window without a session answers; pins and groups belong to one.
pub(crate) const NEEDS_SESSION: &str = "Pins and groups need a session.";

/// What to tell the user once a change is made.
enum Report {
    Pinned(String),
    Unpinned(String),
    Added(String, Id),
    Created(String),
    /// One tab left the group with this name.
    Removed(String, String),
    Ungrouped(String),
    Dissolved(String),
    /// From this name, to the one the catalog now has.
    Renamed(String, Id),
}

/// What a published change left behind.
struct Published {
    /// The session's groups.
    groups: Vec<Group>,
    /// The group that the change created.
    created: Option<Id>,
    /// Why the change, which is in the catalog, could not be synced to disk.
    unconfirmed: Option<io::Error>,
}

impl Report {
    fn text(self, groups: &[Group], created: Option<Id>) -> String {
        let name = |id: Id| {
            let group = groups.iter().find(|group| group.id == id);
            group.map_or("the group", |group| group.name.as_str())
        };
        match self {
            Self::Pinned(tabs) => format!("Pinned {tabs}"),
            Self::Unpinned(tabs) => format!("Unpinned {tabs}"),
            Self::Added(tabs, group) => format!("Added {tabs} to {}", name(group)),
            Self::Created(tabs) => {
                let group = created.map_or("the group", name);
                format!("Created {group} with {tabs}")
            }
            Self::Removed(tab, group) => format!("Removed {tab} from {group}"),
            Self::Ungrouped(tabs) => format!("Ungrouped {tabs}"),
            Self::Dissolved(group) => format!("Ungrouped {group}"),
            Self::Renamed(from, group) => format!("Renamed {from} to {}", name(group)),
        }
    }
}

/// The name of a single tab, or how many there are.
fn tabs_text<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let names: Vec<_> = names.collect();
    match names[..] {
        [name] => name.to_owned(),
        _ => format!("{} tabs", crate::text::grouped(names.len() as u64)),
    }
}

/// The display order of a session's tabs after a change.
///
/// Tabs with a row are sorted by the catalog. A tab without one (a private
/// comparison, or a new tab whose row is not committed) belongs to the
/// ungrouped tabs and stays right after the nearest tab before it that was
/// and still is ungrouped. When there is none, it comes after the tabs that
/// the change put first among the ungrouped ones and before the rest.
fn display_sequence(
    before: &Standing,
    now: &[(TabId, Option<(Placement, u64)>)],
    display: &DisplayOrder,
) -> Vec<TabId> {
    let mut rows: Vec<_> = now
        .iter()
        .filter_map(|(id, row)| row.map(|(placement, order)| (*id, placement, order)))
        .collect();
    rows.sort_by_key(|(_, placement, order)| display.key(*placement, *order));
    let placed = rows
        .iter()
        .take_while(|(_, placement, _)| *placement != Placement::Ungrouped)
        .count();
    let (placed, ungrouped) = rows.split_at(placed);

    let was: HashMap<TabId, Option<Placement>> = before.iter().copied().collect();
    let staying: HashSet<TabId> = ungrouped
        .iter()
        .map(|(id, ..)| *id)
        .filter(|id| was.get(id) == Some(&Some(Placement::Ungrouped)))
        .collect();
    // Tabs without a row by the tab they follow. Every one of them is in
    // `before` unless it is new, and then it stays last.
    let mut followers: HashMap<Option<TabId>, Vec<TabId>> = HashMap::new();
    let without_row = now.iter().filter(|(_, row)| row.is_none());
    let without_row: HashSet<TabId> = without_row.map(|(id, _)| *id).collect();
    let mut anchor = None;
    for (id, _) in before {
        if staying.contains(id) {
            anchor = Some(*id);
        } else if without_row.contains(id) {
            followers.entry(anchor).or_default().push(*id);
        }
    }
    let new = now
        .iter()
        .filter(|(id, row)| row.is_none() && !was.contains_key(id));

    let mut sequence: Vec<TabId> = placed.iter().map(|(id, ..)| *id).collect();
    let arrivals = put_first(before, &staying, ungrouped);
    for (index, (id, ..)) in ungrouped.iter().enumerate() {
        if index == arrivals {
            sequence.extend(followers.remove(&None).unwrap_or_default());
        }
        sequence.push(*id);
        sequence.extend(followers.remove(&Some(*id)).unwrap_or_default());
    }
    sequence.extend(followers.remove(&None).unwrap_or_default());
    sequence.extend(new.map(|(id, _)| *id));
    sequence
}

/// How many of the session's ungrouped tabs, in their new order, were put
/// first by the changes since `before`.
///
/// Tabs join only at the end, and those left alone keep their order. So from
/// the end there are the tabs that joined, which this window has not seen with
/// a row, and then `staying` tabs in their old order. The first tab that does
/// not fit was put first, and so was every tab before it.
fn put_first(
    before: &Standing,
    staying: &HashSet<TabId>,
    ungrouped: &[(TabId, Placement, u64)],
) -> usize {
    let known = before.iter().enumerate();
    let known = known.filter(|(_, (_, was))| was.is_some());
    let known: HashMap<TabId, usize> = known.map(|(old, (id, _))| (*id, old)).collect();
    // Where the tab after this one stood, once there is a staying one.
    let mut next = None;
    for (index, (id, ..)) in ungrouped.iter().enumerate().rev() {
        match known.get(id).copied() {
            None if next.is_none() => {}
            Some(old) if staying.contains(id) && next.is_none_or(|next| old < next) => {
                next = Some(old);
            }
            _ => return index + 1,
        }
    }
    0
}

#[cfg(test)]
pub(in crate::editor::shared) mod tests {
    use super::*;
    use crate::{
        app::{
            AppState, Intent, Modal,
            groups::TABS_CHANGED,
            tab_menu::{Item, tests::open_for},
            tabs::{
                self, Button, Row,
                tests::{check, checked, current, open_at, row},
            },
        },
        command::{Command, Movement},
        document::{FaultInjector, IoPoint},
        editor::{
            shared::tests::{settle, window},
            tests::{contents, saved, stream},
        },
        input::Input,
        recovery::catalog::groups::COLORS,
        ui::{Control, LayoutSnapshot},
    };
    use std::{
        collections::VecDeque,
        fs,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
            mpsc::{Receiver, sync_channel},
        },
    };

    pub(in crate::editor::shared) fn options(root: &tempfile::TempDir) -> Options {
        Options {
            root: root.path().join("state"),
            ..Default::default()
        }
    }

    /// Open a file for each letter and wait until all are loaded.
    pub(in crate::editor::shared) fn open(
        local: &mut Coordinator,
        root: &tempfile::TempDir,
        names: &str,
    ) {
        for name in names.chars().map(String::from) {
            let path = root.path().join(&name);
            fs::write(&path, format!("{name}\n")).unwrap();
            local.open_and_switch(&path).unwrap();
        }
        load_all(local);
    }

    pub(in crate::editor::shared) fn loaded(local: &Coordinator) -> bool {
        let scope = local.session_scope();
        local
            .tabs
            .iter()
            .filter(|tab| tab.scope == scope)
            .all(|tab| {
                let state = local.state(tab.id).unwrap();
                state.info.is_some() && !state.screen.loading
            })
    }

    /// Load every tab of the session, as visiting each of them would.
    pub(in crate::editor::shared) fn load_all(local: &mut Coordinator) {
        let scope = local.session_scope();
        let tabs = local.tabs.iter().filter(|tab| tab.scope == scope);
        for id in tabs.map(|tab| tab.id).collect::<Vec<_>>() {
            local.need(id).unwrap();
        }
        settle(local, loaded);
    }

    #[track_caller]
    pub(in crate::editor::shared) fn tab(local: &Coordinator, label: &str) -> TabId {
        let scope = local.session_scope();
        let mut tabs = local.tabs.iter().filter(|tab| tab.scope == scope);
        tabs.find(|tab| &*tab.label == label).unwrap().id
    }

    /// The screen's tabs in order: `*a` is pinned, `Docs:b` is in a group.
    pub(in crate::editor::shared) fn shown(local: &mut Coordinator) -> String {
        local.summarize();
        let screen = &local.tab.screen;
        let tabs = screen.tabs.iter().map(|tab| match tab.placement {
            Placement::Ungrouped => tab.label.to_string(),
            Placement::Pinned => format!("*{}", tab.label),
            Placement::Group(id) => {
                let group = screen.groups.iter().find(|group| group.id == id);
                format!("{}:{}", group.unwrap().name, tab.label)
            }
        });
        tabs.collect::<Vec<_>>().join(" ")
    }

    pub(in crate::editor::shared) fn group(local: &mut Coordinator, name: &str) -> GroupSummary {
        local.summarize();
        let groups = &local.tab.screen.groups;
        groups
            .iter()
            .find(|group| &*group.name == name)
            .unwrap()
            .clone()
    }

    pub(in crate::editor::shared) fn pin(local: &mut Coordinator, label: &str) {
        let request = PlacementRequest::TogglePin(tab(local, label));
        local.action(Action::Placement(request)).unwrap();
    }

    /// The last notice the window gets while `act` runs, empty without one.
    pub(in crate::editor::shared) fn told(
        local: &mut Coordinator,
        act: impl FnOnce(&mut Coordinator),
    ) -> String {
        let (events, inbox) = sync_channel(256);
        let events = std::mem::replace(&mut local.events, events);
        act(local);
        local.events = events;
        let notices = inbox.try_iter().filter_map(|event| match event {
            Event::Notice(message) => Some(message),
            _ => None,
        });
        notices.last().unwrap_or_default()
    }

    pub(in crate::editor::shared) fn place(local: &mut Coordinator, labels: &str, to: PlaceTo) {
        place_from(local, labels, to, None);
    }

    /// Place tabs for a dialog that waits for the answer to `gate`.
    fn place_from(
        local: &mut Coordinator,
        labels: &str,
        to: PlaceTo,
        gate: Option<Arc<RequestGate>>,
    ) {
        local.summarize();
        let tabs = labels.chars().map(|label| {
            let id = tab(local, &label.to_string());
            let summary = local.tab.screen.tabs.iter().find(|tab| tab.id == id);
            (id, summary.unwrap().placement)
        });
        let request = PlacementRequest::Place {
            session: local.session_scope().unwrap(),
            tabs: tabs.collect(),
            to,
            gate,
        };
        local.action(Action::Placement(request)).unwrap();
    }

    pub(in crate::editor::shared) fn new_group(
        local: &mut Coordinator,
        labels: &str,
        name: &str,
    ) -> Id {
        let to = PlaceTo::NewGroup {
            name: name.into(),
            color: 0,
        };
        place(local, labels, to);
        group(local, name.trim()).id
    }

    pub(in crate::editor::shared) fn collapse(local: &mut Coordinator, id: Id, collapsed: bool) {
        let session = local.session_scope().unwrap();
        local
            .action(Action::CollapseGroup {
                session,
                id,
                collapsed,
            })
            .unwrap();
    }

    /// This window's collapsed flags of the viewed session.
    pub(in crate::editor::shared) fn collapsed(local: &Coordinator) -> Vec<bool> {
        let groups = local.viewed_groups().iter();
        groups.map(|group| group.collapsed).collect()
    }

    /// The flags the catalog has, and its generation.
    fn saved_flags(local: &Coordinator) -> (Vec<bool>, u64) {
        let session = local.session_scope();
        let view = local
            .shared
            .as_ref()
            .unwrap()
            .profile
            .call(move |registry| registry.snapshot(session, None))
            .unwrap()
            .unwrap();
        let flags = view.groups.iter().map(|group| group.collapsed);
        (flags.collect(), view.generation)
    }

    /// Make a waiting save of the collapsed groups due now. It was put off
    /// after `start`.
    fn elapse(local: &mut Coordinator, start: Instant) {
        for groups in local.shared.as_mut().unwrap().groups.values_mut() {
            if let Some(due) = &mut groups.due {
                assert!(*due >= start + SAVE_DELAY, "the save is delayed");
                *due = Instant::now();
            }
        }
        local.poll_shared().unwrap();
    }

    pub(in crate::editor::shared) fn quit(mut local: Coordinator) {
        local.action(Action::FinishQuit).unwrap();
        settle(&mut local, |local| local.quit_ready);
    }

    /// Lets the disk refuse to confirm the next publication after it is armed,
    /// and `more` times after that, so the publication has to be resolved by
    /// its receipt.
    #[derive(Debug, Default)]
    pub(in crate::editor) struct FailSync {
        pub(in crate::editor::shared) armed: AtomicBool,
        pub(in crate::editor::shared) more: AtomicUsize,
        /// How often it is still to refuse.
        pub(in crate::editor::shared) left: AtomicUsize,
    }

    impl FailSync {
        /// What a change says that the disk refuses to confirm twice in a row.
        pub(in crate::editor) const OPEN: &str =
            "Not confirmed on disk yet: injected directory sync failure";

        /// Leave the next publication without the disk's confirmation.
        pub(in crate::editor) fn arm(&self) {
            self.more.store(1, Ordering::Release);
            self.armed.store(true, Ordering::Release);
        }

        /// Whether a publication has met that since.
        pub(in crate::editor) fn is_over(&self) -> bool {
            !self.armed.load(Ordering::Acquire) && self.left.load(Ordering::Acquire) == 0
        }
    }

    impl FaultInjector for FailSync {
        fn check(&self, point: IoPoint) -> io::Result<()> {
            if point == IoPoint::Publish && self.armed.swap(false, Ordering::AcqRel) {
                let more = self.more.load(Ordering::Acquire);
                self.left.store(1 + more, Ordering::Release);
            }
            let left = self.left.load(Ordering::Acquire);
            if point.confirms_catalog() && left > 0 {
                // A block that is not confirmed leads to the other sync.
                if point == IoPoint::DirectorySync {
                    self.left.store(left - 1, Ordering::Release);
                }
                return Err(io::Error::other("injected directory sync failure"));
            }
            Ok(())
        }
    }

    /// Fails every catalog publication while armed.
    #[derive(Debug, Default)]
    struct FailPublish(AtomicBool);

    impl FaultInjector for FailPublish {
        fn check(&self, point: IoPoint) -> io::Result<()> {
            if point == IoPoint::Publish && self.0.load(Ordering::Acquire) {
                return Err(io::Error::other("injected publish failure"));
            }
            Ok(())
        }
    }

    /// C12: the command pins and unpins the active tab, which stays active
    /// while it changes position, and reports each step.
    #[test]
    fn toggling_a_pin_moves_the_tab_and_reports_it() {
        let root = tempfile::tempdir().unwrap();
        let mut local = window(&options(&root));
        open(&mut local, &root, "abc");
        let active = local.tab.screen.tab;
        assert_eq!(told(&mut local, |local| pin(local, "c")), "Pinned c");
        assert_eq!(shown(&mut local), "*c a b");
        assert_eq!(local.tab.screen.tab, active);
        pin(&mut local, "b");
        assert_eq!(shown(&mut local), "*c *b a");
        assert_eq!(told(&mut local, |local| pin(local, "c")), "Unpinned c");
        assert_eq!(shown(&mut local), "*b c a", "first of the others");
        // Previous and Next tab follow the order that is shown.
        local.switch_tab(tab(&local, "b")).unwrap();
        local.action(Action::CycleTab(false)).unwrap();
        assert_eq!(local.tab.screen.tab, Some(tab(&local, "c")));
        // So does the tab shown after a close.
        local.action(Action::RemoveTab(active.unwrap())).unwrap();
        assert_eq!(local.tab.screen.tab, Some(tab(&local, "a")));

        new_group(&mut local, "a", "Docs");
        assert_eq!(
            told(&mut local, |local| pin(local, "a")),
            "Remove a from its group before pinning it."
        );
        assert_eq!(shown(&mut local), "*b Docs:a");
    }

    /// C12: a tab that other windows cannot see is not pinned, and neither is
    /// anything in a window without a session.
    #[test]
    fn only_tabs_of_an_attached_session_are_placed() {
        let root = tempfile::tempdir().unwrap();
        let mut local = window(&options(&root));
        open(&mut local, &root, "a");
        let private = local.admit_tab(None).unwrap();
        let toggle = |local: &mut Coordinator, tab| {
            let request = PlacementRequest::TogglePin(tab);
            told(local, |local| {
                local.action(Action::Placement(request)).unwrap();
            })
        };
        let refused = "This tab cannot be pinned or grouped.";
        assert_eq!(toggle(&mut local, private), refused, "row not committed");
        let named = tab(&local, "a");
        let entry = local.tabs.with_id_mut(private);
        entry.unwrap().comparison_of = Some(named);
        assert_eq!(toggle(&mut local, private), refused, "a comparison");
        local.remove_tab(private).unwrap();

        // A tab of a session that is no longer shown, or of none.
        local.action(Action::NewSession("Other".into())).unwrap();
        let stale = "Tabs changed in another window. Try again.";
        assert_eq!(toggle(&mut local, named), stale);
        assert_eq!(toggle(&mut local, TabId(u64::MAX)), stale);

        let shared = local.shared.as_mut().unwrap();
        shared.selected = None;
        assert_eq!(toggle(&mut local, named), "Pins and groups need a session.");
        let entry = local.tabs.with_id(named).unwrap();
        let row = entry.shared.as_ref().unwrap().row();
        assert_eq!(row.placement, Placement::Ungrouped);
    }

    /// Every other change goes through the same request, and the status row
    /// says what it did or why it did nothing.
    #[test]
    fn group_changes_report_what_they_did() {
        let root = tempfile::tempdir().unwrap();
        let mut local = window(&options(&root));
        open(&mut local, &root, "abcde");
        let session = local.session_scope().unwrap();
        let created = told(&mut local, |local| {
            new_group(local, "ab", " Docs ");
        });
        assert_eq!(created, "Created Docs with 2 tabs");
        let summary = group(&mut local, "Docs");
        let docs = summary.id;
        assert_eq!(summary.tabs, 2);
        assert!(summary.color < COLORS);
        let send = |local: &mut Coordinator, request, message: &str, tabs: &str| {
            let request = Action::Placement(request);
            let told = told(local, |local| local.action(request).map(drop).unwrap());
            assert_eq!(told, message);
            assert_eq!(shown(local), tabs);
        };
        let placed = |local: &mut Coordinator, labels, to, message: &str, tabs: &str| {
            assert_eq!(told(local, |local| place(local, labels, to)), message);
            assert_eq!(shown(local), tabs);
        };
        let to = PlaceTo::Group(docs);
        // `a` is in the group already.
        let tabs = "Docs:a Docs:b Docs:c d e";
        placed(&mut local, "ac", to.clone(), "Added c to Docs", tabs);
        let tabs = "Docs:a Docs:b Docs:c Docs:d Docs:e";
        placed(&mut local, "de", to, "Added 2 tabs to Docs", tabs);
        let to = PlaceTo::Ungrouped;
        let tabs = "Docs:a Docs:b Docs:d Docs:e c";
        placed(&mut local, "c", to.clone(), "Removed c from Docs", tabs);
        let tabs = "Docs:a Docs:b d e c";
        placed(&mut local, "de", to, "Ungrouped 2 tabs", tabs);
        let tabs = "*d *e Docs:a Docs:b c";
        placed(&mut local, "de", PlaceTo::Pinned, "Pinned 2 tabs", tabs);
        send(
            &mut local,
            PlacementRequest::RenameGroup {
                session,
                id: docs,
                expected_name: "Docs".into(),
                name: "Text ".into(),
                gate: None,
            },
            "Renamed Docs to Text",
            "*d *e Text:a Text:b c",
        );
        let section = Section::Pinned;
        let request = PlacementRequest::Dissolve {
            session,
            section,
            gate: None,
        };
        let tabs = "Text:a Text:b d e c";
        send(&mut local, request, "Unpinned 2 tabs", tabs);
        let section = Section::Group(docs);
        let request = PlacementRequest::Dissolve {
            session,
            section,
            gate: None,
        };
        send(&mut local, request.clone(), "Ungrouped Text", "a b d e c");
        assert!(local.tab.screen.groups.is_empty());
        let gone = "That group no longer exists.";
        send(&mut local, request, gone, "a b d e c");
        // A request about a session the window has left changes nothing.
        let request = PlacementRequest::Dissolve {
            session: Id::fresh().unwrap(),
            section: Section::Pinned,
            gate: None,
        };
        let stale = "Tabs changed in another window. Try again.";
        send(&mut local, request, stale, "a b d e c");
    }

    /// C9: changes made in one window appear in the other in the same order,
    /// and disturb nothing there: not its unsaved edits, history or caret, not
    /// its active tab, no loaded document, and not a claim it holds. Its
    /// private comparison stays out of the group made of its neighbours.
    #[test]
    fn another_window_follows_without_losing_anything() {
        let root = tempfile::tempdir().unwrap();
        let options = options(&root);
        let mut peer = window(&options);
        open(&mut peer, &root, "abcd");
        let mut local = window(&options);
        let (events, inbox) = sync_channel(256);
        local.events = events;
        load_all(&mut local);
        assert_eq!(shown(&mut local), "a b c d");

        // An unsaved edit in `b`, which also conflicts with the file on disk,
        // so that its saved version can be opened beside it.
        let edited = tab(&local, "b");
        local.switch_tab(edited).unwrap();
        local.action(Action::Insert("mine ".into())).unwrap();
        fs::write(root.path().join("b"), "disk\n").unwrap();
        local.action(Action::Save(None)).unwrap();
        saved(&mut local);
        let mut conflict = None;
        settle(&mut local, |_| {
            conflict = conflict.or_else(|| {
                inbox.try_iter().find_map(|event| match event {
                    Event::Saved(_, SaveResult::Conflict(conflict), _) => Some(conflict),
                    _ => None,
                })
            });
            conflict.is_some()
        });
        let conflict = conflict.unwrap();
        local.action(Action::OpenSavedVersion(conflict)).unwrap();
        load_all(&mut local);
        let comparison = local.tab.screen.tab.unwrap();
        assert_ne!(comparison, edited);
        local.switch_tab(edited).unwrap();
        // Shown between its neighbours, as after a reorder.
        let from = local.tabs.place(comparison);
        let entry = local.tabs.remove(from.unwrap());
        let after = local.tabs.place(edited).unwrap();
        local.tabs.push(entry);
        local.tabs[after + 1..].rotate_right(1);
        local.summarize();
        let saved_version = local.tabs[after + 1].label.to_string();
        assert_eq!(shown(&mut local), format!("a b {saved_version} c d"));

        let caret = local.tab.screen.position;
        let documents = |local: &Coordinator| {
            let mut documents: Vec<_> = local
                .tabs
                .iter()
                .map(|tab| (tab.id.0, local.state(tab.id).unwrap().screen.document))
                .collect();
            documents.sort_unstable_by_key(|(id, _)| *id);
            documents
        };
        let before = documents(&local);
        let row = |local: &Coordinator, id| {
            let entry = local.tabs.with_id(id).unwrap();
            let attached = entry.shared.as_ref().unwrap();
            (attached.claim, TabAuthority::from(&attached.row))
        };
        let claim = row(&local, edited);
        assert!(claim.0, "the window holds a claim on the tab");

        let version = saved_version.as_str();
        let mut follow = |peer: &mut Coordinator, expected: String| {
            let theirs = shown(peer);
            assert_eq!(expected.replace(&format!(" {version}"), ""), theirs);
            let deadline = crate::test_support::deadline();
            while shown(&mut local) != expected {
                let shown = shown(&mut local);
                assert!(Instant::now() < deadline, "{shown}, not {expected}");
                local.poll_background();
                thread::sleep(Duration::from_millis(5));
                assert!(loaded(&local), "nothing loads again");
            }
            assert_eq!(documents(&local), before);
            assert_eq!(local.tab.screen.tab, Some(edited));
            assert_eq!(local.tab.screen.position, caret);
            assert!(local.tab.screen.modified);
            assert_eq!(row(&local, edited), claim);
        };
        pin(&mut peer, "d");
        follow(&mut peer, format!("*d a b {version} c"));
        // The claimed tab and both neighbours of the comparison are grouped.
        // Nothing before it is ungrouped any more, so it comes first.
        let docs = new_group(&mut peer, "abc", "Docs");
        follow(&mut peer, format!("*d Docs:a Docs:b Docs:c {version}"));
        place(&mut peer, "b", PlaceTo::Ungrouped);
        follow(&mut peer, format!("*d Docs:a Docs:c b {version}"));
        let session = peer.session_scope().unwrap();
        let request = PlacementRequest::RenameGroup {
            session,
            id: docs,
            expected_name: "Docs".into(),
            name: "Text".into(),
            gate: None,
        };
        peer.action(Action::Placement(request)).unwrap();
        follow(&mut peer, format!("*d Text:a Text:c b {version}"));
        for (section, expected) in [
            (Section::Group(docs), format!("*d a c b {version}")),
            (Section::Pinned, format!("d a c b {version}")),
        ] {
            let request = PlacementRequest::Dissolve {
                session,
                section,
                gate: None,
            };
            peer.action(Action::Placement(request)).unwrap();
            follow(&mut peer, expected);
        }
        local
            .action(Action::Command(crate::command::Command::Undo))
            .unwrap();
        assert_eq!(contents(&mut local), "b\n", "undo still reaches the edit");
    }

    /// The order of the tabs that search goes through changed, so a running
    /// search ends, as it does when a tab is closed. Nothing else ends it.
    #[test]
    fn a_new_order_invalidates_a_search() {
        let root = tempfile::tempdir().unwrap();
        let mut local = window(&options(&root));
        open(&mut local, &root, "abc");
        let searching = |local: &mut Coordinator, request| {
            local.search.status.find_submission = Some(1);
            local.action(Action::Placement(request)).unwrap();
            local.search.status.find_submission.is_some()
        };
        let first = PlacementRequest::TogglePin(tab(&local, "a"));
        assert!(searching(&mut local, first), "`a` stays first");
        let last = PlacementRequest::TogglePin(tab(&local, "c"));
        assert!(!searching(&mut local, last));
        assert_eq!(shown(&mut local), "*a *c b");
    }

    /// C8: Save As keeps a tab in place, whether it was a scratch or a file.
    #[test]
    fn save_as_keeps_the_placement() {
        let root = tempfile::tempdir().unwrap();
        let mut local = window(&options(&root));
        open(&mut local, &root, "ab");
        pin(&mut local, "b");
        local.action(Action::New).unwrap();
        local.action(Action::Insert("text".into())).unwrap();
        let label = local.tabs.last().unwrap().label.to_string();
        pin(&mut local, &label);
        for (from, to, expected) in [
            (label.as_str(), "scratch", "*b *scratch a"),
            ("b", "file", "*file *scratch a"),
        ] {
            local.switch_tab(tab(&local, from)).unwrap();
            let path = root.path().join(to);
            local.action(Action::Save(Some(path.clone()))).unwrap();
            settle(&mut local, |local| {
                local.tab.screen.path.as_ref() == Some(&path) && !local.tab.screen.modified
            });
            assert_eq!(shown(&mut local), expected);
            local.shared.as_mut().unwrap().refresh_after_publication();
            settle(&mut local, |local| {
                local.shared.as_ref().unwrap().generation.is_some()
            });
            assert_eq!(shown(&mut local), expected, "as the catalog has it");
        }
    }

    /// C11: a relaunch restores pins, groups, names, colors, the display order
    /// and the collapsed groups.
    #[test]
    fn a_relaunch_restores_pins_and_groups() {
        let root = tempfile::tempdir().unwrap();
        let options = options(&root);
        let mut local = window(&options);
        open(&mut local, &root, "abcde");
        new_group(&mut local, "db", "Docs");
        let two = new_group(&mut local, "a", "Two");
        pin(&mut local, "e");
        let order = shown(&mut local);
        assert_eq!(order, "*e Docs:b Docs:d Two:a c");
        // Still inside the delay when the window quits.
        collapse(&mut local, two, true);
        local.summarize();
        let groups = local.tab.screen.groups.clone();
        quit(local);

        let mut local = window(&options);
        assert_eq!(shown(&mut local), order);
        assert_eq!(local.tab.screen.groups, groups);
        assert_eq!(collapsed(&local), [false, true]);
    }

    /// C11: a window keeps its own collapsed groups while it visits another
    /// session, saves them as it leaves, and saves nothing it did not change.
    #[test]
    fn each_window_keeps_its_own_collapsed_groups() {
        let root = tempfile::tempdir().unwrap();
        let options = options(&root);
        let mut local = window(&options);
        // Every window shows c, so attaching expands neither group.
        open(&mut local, &root, "abc");
        let one = new_group(&mut local, "a", "One");
        let two = new_group(&mut local, "b", "Two");
        let mut peer = window(&options);
        assert_eq!(collapsed(&peer), [false, false]);
        let home = local.session_scope().unwrap();

        collapse(&mut local, one, true);
        assert_eq!(saved_flags(&local).0, [false, false], "saved after a delay");
        local.action(Action::NewSession("Other".into())).unwrap();
        local.action(Action::SelectSession(home)).unwrap();
        assert_eq!(collapsed(&local), [true, false]);
        assert_eq!(saved_flags(&local).0, [true, false], "saved on leaving");

        // The peer has seen the saved flags change and does not take them
        // over. It has changed nothing itself, so leaving saves nothing.
        settle(&mut peer, |peer| {
            peer.shared.as_ref().unwrap().generation.is_some()
        });
        assert_eq!(collapsed(&peer), [false, false]);
        peer.save_all_collapsed();
        assert_eq!(saved_flags(&peer).0, [true, false]);

        // Once it has, its flags are the ones a third window starts with.
        let start = Instant::now();
        collapse(&mut peer, two, true);
        elapse(&mut peer, start);
        assert_eq!(saved_flags(&peer).0, [false, true]);
        let generation = saved_flags(&peer).1;
        elapse(&mut peer, start);
        peer.save_all_collapsed();
        assert_eq!(saved_flags(&peer).1, generation, "saved once");
        let third = window(&options);
        assert_eq!(collapsed(&third), [false, true]);
        assert_eq!(collapsed(&local), [true, false]);

        // A deleted group leaves the set; the others stay as they are.
        place(&mut local, "a", PlaceTo::Ungrouped);
        assert_eq!(collapsed(&local), [false]);
        settle(&mut peer, |peer| collapsed(peer) == [true]);
    }

    /// C11: a save the worker is too busy for is made after the delay; one
    /// that fails in storage is made when the window leaves the session.
    /// Neither gets in the user's way, and Quit goes ahead without it.
    #[test]
    fn a_refused_save_of_collapsed_groups_is_retried() {
        let root = tempfile::tempdir().unwrap();
        let fail = Arc::new(FailPublish::default());
        let options = Options {
            faults: Some(fail.clone()),
            ..options(&root)
        };
        let mut local = window(&options);
        open(&mut local, &root, "a");
        let one = new_group(&mut local, "a", "One");
        let session = local.session_scope().unwrap();

        let (release, held) = sync_channel::<()>(1);
        let profile = &local.shared.as_ref().unwrap().profile;
        let first = profile.submit(move |_| Ok(held.recv().is_ok())).unwrap();
        let mut queued = Vec::new();
        settle_busy(profile, &mut queued);
        let start = Instant::now();
        collapse(&mut local, one, true);
        local.save_collapsed(session);
        release.send(()).unwrap();
        assert!(first.recv().unwrap().unwrap());
        for reply in queued {
            reply.recv().unwrap().unwrap();
        }
        assert_eq!(saved_flags(&local).0, [false]);
        elapse(&mut local, start);
        assert_eq!(saved_flags(&local).0, [true]);

        fail.0.store(true, Ordering::Release);
        collapse(&mut local, one, false);
        let told = told(&mut local, |local| elapse(local, start));
        assert!(
            told.starts_with("Collapsed groups were not saved: "),
            "{told}"
        );
        fail.0.store(false, Ordering::Release);
        assert_eq!(saved_flags(&local).0, [true]);
        local.action(Action::NewSession("Other".into())).unwrap();
        local.action(Action::SelectSession(session)).unwrap();
        assert_eq!(saved_flags(&local).0, [false]);

        // A session closed by another window has nothing left to save.
        let groups = &mut local.shared.as_mut().unwrap().groups;
        let gone = Id::fresh().unwrap();
        let mut state = SessionGroups::default();
        state.adopt(&groups[&session].groups.clone());
        state.collapse(one, true);
        groups.insert(gone, state);
        quit(local);
    }

    /// Fill the worker's queue behind the job it is running.
    fn settle_busy(profile: &Profile, queued: &mut Vec<Receiver<io::Result<()>>>) {
        let deadline = crate::test_support::deadline();
        while queued.len() < 2 {
            assert!(Instant::now() < deadline);
            match profile.submit(|_| Ok(())) {
                Ok(reply) => queued.push(reply),
                Err(_) => thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    /// C13: a change whose publication was not confirmed is resolved by its
    /// receipt, and the window reports it as made, once.
    #[test]
    fn an_uncertain_change_is_reported_once_it_is_resolved() {
        let root = tempfile::tempdir().unwrap();
        let fail = Arc::new(FailSync::default());
        let options = Options {
            faults: Some(fail.clone()),
            ..options(&root)
        };
        let mut local = window(&options);
        open(&mut local, &root, "ab");
        let (events, inbox) = sync_channel(256);
        local.events = events;
        let armed = |fail: &FailSync| {
            fail.armed.store(true, Ordering::Release);
        };
        let generation = saved_flags(&local).1;
        armed(&fail);
        let docs = new_group(&mut local, "b", "Docs");
        assert_eq!(shown(&mut local), "Docs:b a");
        armed(&fail);
        let request = PlacementRequest::RenameGroup {
            session: local.session_scope().unwrap(),
            id: docs,
            expected_name: "Docs".into(),
            name: "Text".into(),
            gate: None,
        };
        local.action(Action::Placement(request)).unwrap();
        assert_eq!(shown(&mut local), "Text:b a");
        assert!(!fail.armed.load(Ordering::Acquire), "both were uncertain");
        assert_eq!(saved_flags(&local).1, generation + 2);
        let told: Vec<_> = inbox.try_iter().collect();
        assert!(
            matches!(&told[..], [Event::Notice(created), Event::Notice(renamed)]
                if created == "Created Docs with b" && renamed == "Renamed Docs to Text"),
            "no alert: {told:?}"
        );
    }

    /// C13: when the disk refuses the sync again and again, the change is in
    /// the catalog all the same. The window shows it and says what is open, to
    /// a dialog too, so nobody makes it twice. It is confirmed before the next.
    #[test]
    fn a_change_that_stays_uncertain_is_shown_and_reported() {
        let root = tempfile::tempdir().unwrap();
        let fail = Arc::new(FailSync::default());
        let options = Options {
            faults: Some(fail.clone()),
            ..options(&root)
        };
        let mut local = window(&options);
        open(&mut local, &root, "abc");
        let (events, inbox) = sync_channel(256);
        local.events = events;
        let arm = |more| {
            fail.more.store(more, Ordering::Release);
            fail.armed.store(true, Ordering::Release);
        };
        let new_group = |local: &mut Coordinator, tab: &str, name: &str| {
            let gate = Arc::new(RequestGate::default());
            let to = PlaceTo::NewGroup {
                name: name.into(),
                color: 0,
            };
            place_from(local, tab, to, Some(gate.clone()));
            let (answer, message) = answered(&inbox, &gate);
            assert_eq!(answer, [Ok(())], "the dialog closes");
            message
        };

        // The window reads the change back, which confirms it.
        arm(1);
        assert_eq!(new_group(&mut local, "a", "Text"), "Created Text with a");
        assert!(fail.is_over());
        assert_eq!(shown(&mut local), "Text:a b c");

        // It cannot do that either, and shows it with its next look.
        arm(2);
        let expected = format!("Created the group with b. {}", FailSync::OPEN);
        assert_eq!(new_group(&mut local, "b", "Docs"), expected);
        assert!(fail.is_over());
        settle(&mut local, |local| local.viewed_groups().len() == 2);
        assert_eq!(shown(&mut local), "Text:a Docs:b c");

        // What another window did is not confirmed either: no change is made
        // on top of it, and the first one stays.
        fail.left.store(1, Ordering::Release);
        crate::editor::shared::tests::create_elsewhere(&root, "Other");
        let request = PlacementRequest::TogglePin(tab(&local, "c"));
        assert!(local.action(Action::Placement(request)).is_err());
        assert_eq!(shown(&mut local), "Text:a Docs:b c");

        while inbox.try_recv().is_ok() {}
        assert_eq!(told(&mut local, |local| pin(local, "c")), "Pinned c");
        assert_eq!(shown(&mut local), "*c Text:a Docs:b");

        // The collapsed groups are saved, too, and nobody has to know more.
        arm(1);
        let docs = group(&mut local, "Docs").id;
        let start = Instant::now();
        collapse(&mut local, docs, true);
        assert_eq!(told(&mut local, |local| elapse(local, start)), "");
        assert_eq!(saved_flags(&local).0, [false, true]);
        quit(local);
        let mut again = window(&options);
        load_all(&mut again);
        assert_eq!(shown(&mut again), "*c Text:a Docs:b");
    }

    /// Stage 08: another window groups a tab, and before this window has seen
    /// that it publishes something for the same tab. The row it gets back is
    /// in the group already, and the tab goes there with it: the group is in
    /// one piece on the screen at all times.
    #[test]
    fn a_published_row_brings_its_place() {
        type Publish = fn(&mut Coordinator, TabId, &tempfile::TempDir);
        let convert: Publish = |local, tab, root| {
            let path = root.path().join("new");
            local.convert_shared_to_named(tab, &path).unwrap();
        };
        let checkpoint: Publish = |local, _, _| {
            // The next observation is far off.
            local.shared.as_mut().unwrap().checkpoint_due = Instant::now();
            let deadline = crate::test_support::deadline();
            while local.tab.screen.message != "Scratch checkpoint retained" {
                assert!(Instant::now() < deadline);
                local.poll_checkpoints().unwrap();
                thread::sleep(Duration::from_millis(2));
            }
        };
        let save_as: Publish = |local, _, root| {
            let path = root.path().join("named");
            local.action(Action::Save(Some(path.clone()))).unwrap();
            saved(local);
            assert_eq!(local.tab.screen.path, Some(path));
        };
        for publish in [convert, checkpoint, save_as] {
            let root = tempfile::tempdir().unwrap();
            let options = options(&root);
            let mut local = window(&options);
            open(&mut local, &root, "abc");
            new_group(&mut local, "a", "Docs");
            local.action(Action::New).unwrap();
            local.action(Action::Insert("text".into())).unwrap();
            let scratch = local.tab.screen.tab.unwrap();
            let session = local.session_scope().unwrap();
            let id = local.placed_row(session, scratch).unwrap().id;
            let mut peer = window(&options);
            let there = peer.tabs.iter().find(|tab| {
                let row = tab.shared.as_ref().map(|tab| tab.row.id);
                row == Some(id)
            });
            let there = there.unwrap().id;
            let docs = group(&mut peer, "Docs").id;
            let request = PlacementRequest::Place {
                session: peer.session_scope().unwrap(),
                tabs: vec![(there, Placement::Ungrouped)],
                to: PlaceTo::Group(docs),
                gate: None,
            };
            peer.action(Action::Placement(request)).unwrap();

            assert!(shown(&mut local).starts_with("Docs:a b c "), "not seen yet");
            publish(&mut local, scratch, &root);
            local.summarize();
            let tabs = &local.tab.screen.tabs;
            let ids: Vec<_> = tabs.iter().map(|tab| tab.id).collect();
            let of = |label| tab(&local, label);
            assert_eq!(ids, [of("a"), scratch, of("b"), of("c")]);
            assert_eq!(tabs[1].placement, Placement::Group(docs));
            assert_eq!(local.tab.screen.groups[0].tabs, 2);
        }
    }

    /// Stage 08: new and opened files arrive ungrouped at the end, whatever is
    /// pinned or grouped and whichever tab is active.
    #[test]
    fn new_tabs_arrive_ungrouped_at_the_end() {
        let root = tempfile::tempdir().unwrap();
        let mut local = window(&options(&root));
        open(&mut local, &root, "abcdef");
        pin(&mut local, "f");
        pin(&mut local, "b");
        new_group(&mut local, "ec", "Docs");
        // `b` becomes the first ungrouped tab, which reissues every order.
        pin(&mut local, "b");
        assert_eq!(shown(&mut local), "*f Docs:c Docs:e b a d");
        for (n, active) in ["f", "c", "b"].into_iter().enumerate() {
            local.switch_tab(tab(&local, active)).unwrap();
            let before = shown(&mut local);
            let name = ["x", "y", "z"][n];
            let path = root.path().join(name);
            fs::write(&path, "text\n").unwrap();
            local.action(Action::Open(path)).unwrap();
            settle(&mut local, |local| !local.tab.screen.loading);
            let after = format!("{before} {name}");
            assert_eq!(shown(&mut local), after, "opened from {active}");
            local.switch_tab(tab(&local, active)).unwrap();
            local.action(Action::New).unwrap();
            let label = local.tabs.last().unwrap().label.to_string();
            assert_eq!(shown(&mut local), format!("{after} {label}"));
        }
        // The catalog has the same order.
        let expected = shown(&mut local);
        let mut peer = window(&options(&root));
        assert_eq!(shown(&mut peer), expected);
    }

    /// Stage 08: standard input and a followed file are pinned and grouped
    /// like files. They stay there while text arrives, and when the stream
    /// becomes a scratch.
    #[test]
    fn streams_are_pinned_and_grouped() {
        use std::io::Write;
        let root = tempfile::tempdir().unwrap();
        let mut local = window(&options(&root));
        open(&mut local, &root, "ab");
        let (stdin, mut writer) = stream(&mut local);
        let log = root.path().join("log");
        fs::write(&log, "one\n").unwrap();
        let source = crate::stream::Source::Follow(log.clone());
        local.add_stream(source, true).unwrap();
        let follower = local.tab.screen.tab.unwrap();
        let length = |local: &Coordinator, tab, expected| {
            let info = local.state(tab).and_then(|state| state.info.as_ref());
            info.is_some_and(|info| info.len == expected)
        };
        settle(&mut local, |local| length(local, follower, 4));

        let request = PlacementRequest::TogglePin(stdin);
        local.action(Action::Placement(request)).unwrap();
        let request = PlacementRequest::Place {
            session: local.session_scope().unwrap(),
            tabs: vec![(follower, Placement::Ungrouped)],
            to: PlaceTo::NewGroup {
                name: "Logs".into(),
                color: 0,
            },
            gate: None,
        };
        local.action(Action::Placement(request)).unwrap();
        let ids = |local: &mut Coordinator| {
            let shown = shown(local);
            let ids: Vec<_> = local.tab.screen.tabs.iter().map(|tab| tab.id).collect();
            (ids, shown)
        };
        let (order, before) = ids(&mut local);
        assert_eq!(order, [stdin, follower, tab(&local, "a"), tab(&local, "b")]);
        assert!(
            before.starts_with('*') && before.contains(" Logs:"),
            "{before}"
        );

        writer.write_all(b" more").unwrap();
        fs::write(&log, "one\ntwo\n").unwrap();
        settle(&mut local, |local| {
            length(local, stdin, 9) && length(local, follower, 8)
        });
        assert_eq!(ids(&mut local), (order.clone(), before));
        drop(writer);
        settle(&mut local, |local| {
            local
                .state(stdin)
                .is_some_and(|state| state.screen.stream.is_none())
        });
        let (now, after) = ids(&mut local);
        assert_eq!(now, order);
        assert!(
            after.starts_with('*') && after.contains(" Logs:"),
            "{after}"
        );
    }

    /// Stage 08: Close Tab closes a pinned tab like any other, after the
    /// question about unsaved text.
    #[test]
    fn close_tab_closes_a_pinned_tab() {
        let root = tempfile::tempdir().unwrap();
        let mut local = window(&options(&root));
        open(&mut local, &root, "abc");
        pin(&mut local, "a");
        pin(&mut local, "b");
        let mut window = Window::new(local, "a");
        window.command(Command::CloseTab, |_, _| {});
        assert_eq!(shown(&mut window.local), "*b c");
        let b = tab(&window.local, "b");
        assert_eq!(window.local.tab.screen.tab, Some(b));
        window.local.action(Action::Insert("new ".into())).unwrap();
        window.show();
        window.command(Command::CloseTab, |_, _| {});
        assert!(matches!(window.app.modal, Some(Modal::Confirm(..))));
        assert_eq!(shown(&mut window.local), "*b c");
        window.app.focus = Some(Control::ConfirmDiscard);
        window.command(Command::Activate, |_, _| {});
        assert_eq!(shown(&mut window.local), "c");
    }

    /// Tabs without a row stay after the ungrouped tab they followed. When it
    /// is no longer there, they follow the one before it, and otherwise come
    /// after whatever the change put first.
    #[test]
    fn tabs_without_a_row_keep_their_neighbour() {
        use Placement::{Pinned as P, Ungrouped as U};
        let docs = Placement::Group(Id::fresh().unwrap());
        let check = |before: &[(u64, Option<Placement>)],
                     now: &[(u64, Option<(Placement, u64)>)],
                     expected: &[u64]| {
            let before: Standing = before.iter().map(|(id, was)| (TabId(*id), *was)).collect();
            let now: Vec<_> = now.iter().map(|(id, row)| (TabId(*id), *row)).collect();
            let sequence = display_sequence(&before, &now, &DisplayOrder::default());
            assert_eq!(
                sequence,
                expected.iter().map(|id| TabId(*id)).collect::<Vec<_>>()
            );
        };
        // 10 and 11 have no row.
        let before = [
            (1, Some(U)),
            (2, Some(U)),
            (10, None),
            (11, None),
            (3, Some(U)),
        ];
        let rows = |one, two, three| {
            [
                (1, Some(one)),
                (2, Some(two)),
                (10, None),
                (11, None),
                (3, Some(three)),
            ]
        };
        check(&before, &rows((U, 1), (U, 2), (U, 3)), &[1, 2, 10, 11, 3]);
        check(&before, &rows((U, 1), (P, 4), (U, 3)), &[2, 1, 10, 11, 3]);
        check(
            &before,
            &rows((docs, 4), (docs, 5), (U, 3)),
            &[1, 2, 10, 11, 3],
        );
        check(
            &before,
            &rows((docs, 4), (docs, 5), (P, 6)),
            &[3, 1, 2, 10, 11],
        );
        // Unpinned tabs come first, before a tab that follows nothing.
        let before = [(1, Some(P)), (2, Some(docs)), (10, None), (3, Some(U))];
        let now = [
            (1, Some((U, 5))),
            (2, Some((U, 6))),
            (10, None),
            (3, Some((U, 7))),
            // A peer's new tab is the last one.
            (4, Some((U, 8))),
        ];
        check(&before, &now, &[1, 2, 10, 3, 4]);
        // Between two polls a peer added 5 and pinned and unpinned it, so this
        // window never saw it in another section.
        let before = [(1, Some(P)), (10, None), (3, Some(U))];
        let now = [
            (1, Some((P, 1))),
            (10, None),
            (3, Some((U, 7))),
            (5, Some((U, 6))),
        ];
        check(&before, &now, &[1, 5, 10, 3]);
        // The same with a tab that was ungrouped before.
        let before = [(10, None), (3, Some(U)), (4, Some(U))];
        let now = [(10, None), (3, Some((U, 7))), (4, Some((U, 6)))];
        check(&before, &now, &[4, 10, 3]);
        // A tab that a peer put first brings along the one that follows it.
        let before = [(3, Some(U)), (4, Some(U)), (10, None), (5, Some(U))];
        let now = [
            (3, Some((U, 7))),
            (4, Some((U, 6))),
            (10, None),
            (5, Some((U, 8))),
        ];
        check(&before, &now, &[4, 10, 3, 5]);
        // 1 was unpinned, and then 3 put first as well.
        let before = [(1, Some(P)), (10, None), (3, Some(U)), (4, Some(U))];
        let now = [
            (1, Some((U, 6))),
            (10, None),
            (3, Some((U, 5))),
            (4, Some((U, 8))),
        ];
        check(&before, &now, &[3, 1, 10, 4]);
        // 5 was added and put first, and then 1 as well.
        let before = [(10, None), (1, Some(U)), (3, Some(U))];
        let now = [
            (10, None),
            (1, Some((U, 6))),
            (3, Some((U, 8))),
            (5, Some((U, 7))),
        ];
        check(&before, &now, &[1, 5, 10, 3]);
        // The row of a tab opened here was committed: 4 was added, not put first.
        let before = [(10, None), (3, Some(U)), (4, None)];
        let now = [(10, None), (3, Some((U, 1))), (4, Some((U, 2)))];
        check(&before, &now, &[10, 3, 4]);
        // With no tab left to stay, it still comes after those put first and
        // before one that was added.
        let before = [(1, Some(P)), (10, None)];
        let now = [(1, Some((U, 5))), (10, None), (4, Some((U, 8)))];
        check(&before, &now, &[1, 10, 4]);
        let before = [(10, None)];
        check(&before, &[(10, None), (4, Some((U, 8)))], &[10, 4]);
    }
    /// Whatever happened to three tabs, no tab is lost, and the one without a
    /// row follows its neighbour or else the pinned and newly unpinned tabs.
    #[test]
    fn every_change_keeps_every_tab() {
        use Placement::{Pinned as P, Ungrouped as U};
        let own = TabId(10);
        let place = |bits: usize, n: usize| if bits >> n & 1 == 0 { U } else { P };
        let orders = [
            [1, 2, 3],
            [1, 3, 2],
            [2, 1, 3],
            [2, 3, 1],
            [3, 1, 2],
            [3, 2, 1],
        ];
        for case in 0..8 * 8 * 4 * orders.len() {
            let (was, is, at) = (case % 8, case / 8 % 8, case / 64 % 4);
            let order = orders[case / 256];
            let mut before: Standing = (0..3)
                .map(|n| (TabId(n as u64), Some(place(was, n))))
                .collect();
            before.insert(at, (own, None));
            let mut now: Vec<_> = (0..3)
                .map(|n| (TabId(n as u64), Some((place(is, n), order[n]))))
                .collect();
            now.push((own, None));
            let sequence = display_sequence(&before, &now, &DisplayOrder::default());

            let mut sorted = sequence.clone();
            sorted.sort_unstable_by_key(|id| id.0);
            assert_eq!(sorted, now.iter().map(|(id, _)| *id).collect::<Vec<_>>());
            let position = sequence.iter().position(|id| *id == own).unwrap();
            let state = format!("{before:?} {now:?} {sequence:?}");
            let neighbour = (0..at.min(3)).rev().find(|n| place(was | is, *n) == U);
            if let Some(n) = neighbour {
                assert_eq!(sequence[position - 1], TabId(n as u64), "{state}");
            } else {
                let after = &sequence[position..];
                let first = |n: usize| place(was | is, n) != U;
                assert!(
                    (0..3).all(|n| !(first(n) && after.contains(&TabId(n as u64)))),
                    "{state}"
                );
            }
        }
    }

    /// The answers a dialog got, in order, and the last notice beside them.
    fn answered(
        inbox: &Receiver<Event>,
        gate: &Arc<RequestGate>,
    ) -> (Vec<Result<(), String>>, String) {
        let (mut answers, mut notice) = (Vec::new(), String::new());
        for event in inbox.try_iter() {
            match event {
                Event::Placed(of, result) if Arc::ptr_eq(&of, gate) => {
                    answers.push(result.map_err(|error| error.to_string()));
                }
                Event::Notice(message) => notice = message,
                _ => {}
            }
        }
        (answers, notice)
    }

    fn answers(inbox: &Receiver<Event>, gate: &Arc<RequestGate>) -> Vec<Result<(), String>> {
        answered(inbox, gate).0
    }

    /// C5, C6, C8: a dialog that waits for its request is told when the change
    /// is made, and why it was not when it can offer something else. Any other
    /// refusal closes it and goes to the status row, and a request dismissed
    /// before its turn changes nothing.
    #[test]
    fn a_waiting_dialog_gets_one_answer() {
        let root = tempfile::tempdir().unwrap();
        let fail = Arc::new(FailPublish::default());
        let options = Options {
            faults: Some(fail.clone()),
            ..options(&root)
        };
        let mut local = window(&options);
        open(&mut local, &root, "abcd");
        let (events, inbox) = sync_channel(256);
        local.events = events;
        let ask = |local: &mut Coordinator, labels: &str, to: PlaceTo| {
            let gate = Arc::<RequestGate>::default();
            place_from(local, labels, to, Some(gate.clone()));
            assert!(!gate.dismiss(), "taken up");
            let (answers, notice) = answered(&inbox, &gate);
            assert_eq!(answers.len(), 1, "{answers:?}");
            (answers.into_iter().next().unwrap(), notice)
        };
        let named = |name: &str| PlaceTo::NewGroup {
            name: name.into(),
            color: 3,
        };
        let done = |message: &str| (Ok(()), message.to_owned());
        let refused = |error: &str| (Err(error.to_owned()), String::new());

        let answer = ask(&mut local, "a", named("Docs"));
        assert_eq!(answer, done("Created Docs with a"));
        let docs = group(&mut local, "Docs");
        assert_eq!(docs.color, 3, "C7: the proposed color is free");
        let answer = ask(&mut local, "b", PlaceTo::Group(docs.id));
        assert_eq!(answer, done("Added b to Docs"));
        let answer = ask(&mut local, "c", named("docs"));
        assert_eq!(answer, refused("A group named Docs already exists."));
        // Moving the last tab away deletes a group.
        let answer = ask(&mut local, "ab", named("Text"));
        assert_eq!(answer, done("Created Text with 2 tabs"));
        assert_ne!(group(&mut local, "Text").color, 3, "C7: taken when made");
        let answer = ask(&mut local, "c", PlaceTo::Group(docs.id));
        let gone = "That group no longer exists. Choose again.";
        assert_eq!(answer, refused(gone));
        pin(&mut local, "d");
        let text = PlaceTo::Group(group(&mut local, "Text").id);
        let answer = ask(&mut local, "d", text.clone());
        assert_eq!(answer, done("Unpin d before adding it to a group."));

        fail.0.store(true, Ordering::Release);
        let (answer, message) = ask(&mut local, "c", text.clone());
        let error = answer.unwrap_err();
        assert!(error.contains("injected publish failure"), "{error}");
        assert_eq!(message, "");
        let gate = Arc::<RequestGate>::default();
        let request = PlacementRequest::Dissolve {
            session: local.session_scope().unwrap(),
            section: Section::Pinned,
            gate: Some(gate.clone()),
        };
        local.action(Action::Placement(request)).unwrap();
        assert_eq!(answers(&inbox, &gate), [Err(error)]);
        fail.0.store(false, Ordering::Release);

        let gate = Arc::<RequestGate>::default();
        assert!(gate.dismiss());
        place_from(&mut local, "c", text, Some(gate.clone()));
        assert!(answers(&inbox, &gate).is_empty());
        assert_eq!(shown(&mut local), "*d Text:a Text:b c");
    }

    /// C6, C7: another window takes the name and then the color between the
    /// dialog opening and Add.
    #[test]
    fn a_name_or_color_taken_meanwhile_is_noticed() {
        let root = tempfile::tempdir().unwrap();
        let options = options(&root);
        let mut local = window(&options);
        open(&mut local, &root, "abc");
        let mut peer = window(&options);
        load_all(&mut peer);
        let (events, inbox) = sync_channel(256);
        local.events = events;
        // `new_group` proposes color 0.
        new_group(&mut peer, "a", "Docs");
        let gate = Arc::<RequestGate>::default();
        let to = |name: &str| PlaceTo::NewGroup {
            name: name.into(),
            color: 0,
        };
        place_from(&mut local, "b", to("DOCS"), Some(gate.clone()));
        let taken = "A group named Docs already exists.";
        assert_eq!(answers(&inbox, &gate), [Err(taken.to_owned())]);
        assert_eq!(shown(&mut local), "a b c", "nothing changed");
        let gate = Arc::<RequestGate>::default();
        place_from(&mut local, "b", to("Text"), Some(gate.clone()));
        assert_eq!(answers(&inbox, &gate), [Ok(())]);
        assert_eq!(shown(&mut local), "Docs:a Text:b c");
        assert_eq!(group(&mut local, "Docs").color, 0);
        assert_ne!(group(&mut local, "Text").color, 0);
        // The other window shows both.
        settle(&mut peer, |peer| peer.viewed_groups().len() == 2);
        assert_eq!(shown(&mut peer), "Docs:a Text:b c");
    }

    /// A window's terminal side and editor, stepped by hand.
    pub(in crate::editor::shared) struct Window {
        pub(in crate::editor::shared) app: AppState,
        pub(in crate::editor::shared) local: Coordinator,
        inbox: Receiver<Event>,
        sequence: u64,
        /// Whether an action may fail. The window hears of it then.
        may_fail: bool,
    }

    impl Window {
        pub(in crate::editor::shared) fn new(mut local: Coordinator, active: &str) -> Self {
            let (events, inbox) = sync_channel(256);
            local.events = events;
            local.switch_tab(tab(&local, active)).unwrap();
            let mut app = AppState::new();
            app.focus = Some(Control::Content);
            let mut window = Self {
                app,
                local,
                inbox,
                sequence: 0,
                may_fail: false,
            };
            window.show();
            window
        }

        fn layout(&mut self) -> LayoutSnapshot {
            self.sequence += 1;
            let area = ratatui::layout::Rect::new(0, 0, 80, 24);
            let layout = LayoutSnapshot::for_app(area, &self.app, self.sequence);
            self.app.sync_layout(&layout);
            layout
        }

        /// Run a command and everything that follows from it, until the window
        /// waits for the user. `before` runs ahead of each action.
        pub(in crate::editor::shared) fn command(
            &mut self,
            command: Command,
            mut before: impl FnMut(&mut Coordinator, &Action),
        ) {
            let layout = self.layout();
            let intent = self.app.input(Input::Command(command), &layout);
            let mut intents = VecDeque::from_iter(intent);
            while let Some(intent) = intents.pop_front() {
                let action = match intent {
                    Intent::Editor(action) => action,
                    Intent::Sequence(steps) => {
                        assert!(intents.is_empty());
                        intents.extend(steps);
                        continue;
                    }
                    intent => panic!("unexpected {intent:?}"),
                };
                before(&mut self.local, &action);
                self.sequence += 1;
                self.local.active_sequence = self.sequence;
                match action {
                    Action::Guard(after) | Action::Discard(after, _) => {
                        self.app.expect_guard_for(self.sequence, after);
                    }
                    Action::GuardInSection(tab, ..) => {
                        let after = After::Close(tab);
                        self.app.expect_guard_for(self.sequence, after);
                    }
                    _ => {}
                }
                let subject = action.subject();
                if let Err(error) = self.local.action(action) {
                    assert!(self.may_fail, "{error}");
                    self.local.report_failure(subject, &error);
                }
                self.show();
                for event in self.inbox.try_iter().collect::<Vec<_>>() {
                    intents.extend(self.app.event(event));
                }
            }
        }

        /// Highlight a row of the Tabs pane and press one of its buttons.
        pub(in crate::editor::shared) fn press(
            &mut self,
            row: &str,
            button: Button,
            before: impl FnMut(&mut Coordinator, &Action),
        ) {
            open_at(&mut self.app, row);
            self.app.focus = Some(Control::TabsButton(button));
            self.command(Command::Activate, before);
        }

        /// Open the context menu of a tab or a group, from the strip or from
        /// the pane, and choose an item.
        fn choose(
            &mut self,
            name: &str,
            item: Item,
            in_pane: bool,
            before: impl FnMut(&mut Coordinator, &Action),
        ) {
            open_for(&mut self.app, name, in_pane);
            self.app.focus = Some(Control::TabMenuItem(item));
            self.command(Command::Activate, before);
        }

        pub(in crate::editor::shared) fn show(&mut self) {
            self.local.summarize();
            self.local.tab.screen.session = self.local.session_row();
            self.app.update(self.local.tab.screen.clone(), false);
        }

        /// The prompt's title line, when one is open.
        fn progress(&self) -> Option<(usize, usize)> {
            matches!(self.app.modal, Some(Modal::Confirm(..)))
                .then(|| self.app.tab_close.as_ref())
                .flatten()
                .map(|batch| (batch.position, batch.total))
        }
    }

    /// C5, C9: groups are made, joined, changed and left by command alone. The
    /// tab stays active, a group without tabs is gone, and another window
    /// shows the same.
    #[test]
    fn groups_are_made_and_left_by_command() {
        let root = tempfile::tempdir().unwrap();
        let options = options(&root);
        let mut local = window(&options);
        open(&mut local, &root, "abcd");
        let mut peer = window(&options);
        let mut window = Window::new(local, "c");
        let add = Command::AddTabToGroup;
        let remove = Command::RemoveTabFromGroup;
        for (active, command, name, message, expected) in [
            ("c", add, "Docs", "Created Docs with c", "Docs:c a b d"),
            ("a", add, "", "Added a to Docs", "Docs:c Docs:a b d"),
            ("a", add, "Text", "Created Text with a", "Docs:c Text:a b d"),
            ("c", add, "", "Added c to Text", "Text:a Text:c b d"),
            ("c", remove, "", "Removed c from Text", "Text:a c b d"),
            ("c", remove, "", "c is not in a group.", "Text:a c b d"),
            ("a", remove, "", "Removed a from Text", "a c b d"),
        ] {
            let target = tab(&window.local, active);
            window.local.switch_tab(target).unwrap();
            window.show();
            window.command(command, |_, _| {});
            if command == add {
                assert!(matches!(window.app.modal, Some(Modal::GroupChooser(_))));
                if !name.is_empty() {
                    let layout = window.layout();
                    window.app.input(Input::Text(name.into()), &layout);
                }
                window.command(Command::Activate, |_, _| {});
            }
            assert!(window.app.modal.is_none());
            assert_eq!(window.app.status.text(), message);
            assert_eq!(shown(&mut window.local), expected);
            assert_eq!(window.local.tab.screen.tab, Some(target));
            let deadline = crate::test_support::deadline();
            while shown(&mut peer) != expected {
                assert!(Instant::now() < deadline, "{}", shown(&mut peer));
                peer.poll_background();
                thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(window.local.viewed_groups().is_empty());
    }

    /// C10: from a grouped tab, expanded or collapsed, only its group's tabs
    /// close, and from an ungrouped one only ungrouped tabs, comparisons among
    /// them. The target stays active.
    #[test]
    fn closing_beside_a_tab_closes_only_its_section() {
        const LEFT: Command = Command::CloseTabsToLeft;
        const RIGHT: Command = Command::CloseTabsToRight;
        for (active, collapsed, command, expected, message) in [
            (
                "c",
                false,
                LEFT,
                "*a Docs:c Docs:d Text:e f = g h",
                "Closed 1 tab",
            ),
            (
                "c",
                true,
                RIGHT,
                "*a Docs:b Docs:c Text:e f = g h",
                "Closed 1 tab",
            ),
            (
                "b",
                true,
                RIGHT,
                "*a Docs:b Text:e f = g h",
                "Closed 2 tabs",
            ),
            (
                "g",
                false,
                LEFT,
                "*a Docs:b Docs:c Docs:d Text:e g h",
                "Closed 2 tabs",
            ),
            (
                "f",
                false,
                RIGHT,
                "*a Docs:b Docs:c Docs:d Text:e f",
                "Closed 3 tabs",
            ),
        ] {
            let root = tempfile::tempdir().unwrap();
            let mut local = window(&options(&root));
            open(&mut local, &root, "abcdefgh");
            pin(&mut local, "a");
            let docs = new_group(&mut local, "bcd", "Docs");
            new_group(&mut local, "e", "Text");
            collapse(&mut local, docs, collapsed);
            // A private comparison of `f` beside it.
            let private = local.admit_tab(None).unwrap();
            let mut entry = local.tabs.remove(local.tabs.len() - 1);
            entry.comparison_of = Some(tab(&local, "f"));
            entry.label = "=".into();
            entry.state.as_deref_mut().unwrap().screen.loading = false;
            assert_eq!(entry.id, private);
            let f = tab(&local, "f");
            let at = local.tabs.place(f).unwrap();
            local.tabs.push(entry);
            local.tabs[at + 1..].rotate_right(1);
            let all = "*a Docs:b Docs:c Docs:d Text:e f = g h";
            assert_eq!(shown(&mut local), all);

            let mut window = Window::new(local, active);
            let target = window.local.tab.screen.tab;
            window.command(command, |_, _| {});
            assert_eq!(shown(&mut window.local), expected);
            assert_eq!(window.app.status.text(), message);
            assert_eq!(window.local.tab.screen.tab, target);
            assert!(window.app.modal.is_none() && window.app.tab_close.is_none());
            assert_eq!(window.app.focus, Some(Control::Content));
        }
    }

    /// C11: an unsaved tab asks with the batch's progress. Cancel keeps it and
    /// the later ones, Discard goes on, and both end in the editor.
    #[test]
    fn a_batch_asks_about_unsaved_tabs() {
        for cancel in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let mut local = window(&options(&root));
            open(&mut local, &root, "abcde");
            local.switch_tab(tab(&local, "c")).unwrap();
            local.action(Action::Insert("mine ".into())).unwrap();
            let mut window = Window::new(local, "a");
            let target = window.local.tab.screen.tab;
            window.command(Command::CloseTabsToRight, |_, _| {});
            assert_eq!(window.progress(), Some((2, 4)));
            assert_eq!(shown(&mut window.local), "a c d e");
            if cancel {
                window.command(Command::Cancel, |_, _| {});
                assert_eq!(shown(&mut window.local), "a c d e");
            } else {
                window.app.focus = Some(Control::ConfirmDiscard);
                window.command(Command::Activate, |_, _| {});
                assert_eq!(shown(&mut window.local), "a");
                assert_eq!(window.app.status.text(), "Closed 4 tabs");
            }
            assert!(window.app.modal.is_none() && window.app.tab_close.is_none());
            assert_eq!(window.app.focus, Some(Control::Content));
            assert_eq!(window.local.tab.screen.tab, target);
            assert_eq!(fs::read_to_string(root.path().join("c")).unwrap(), "c\n");
        }
    }

    /// Stage 08: another window keeps the text of its stream and its unsaved
    /// edits. A batch closes the other tabs all the same, from the strip and from
    /// the pane, and then says what is still open. So does the next one.
    #[test]
    fn a_batch_goes_on_past_what_another_window_keeps() {
        let root = tempfile::tempdir().unwrap();
        let options = options(&root);
        let mut owner = window(&options);
        open(&mut owner, &root, "a");
        let (_stream, _writer) = stream(&mut owner);
        open(&mut owner, &root, "bcde");
        owner.switch_tab(tab(&owner, "c")).unwrap();
        owner.action(Action::Insert("mine ".into())).unwrap();
        let mut peer = window(&options);
        let theirs = "Stdin (another window)";
        for id in peer.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>() {
            peer.need(id).unwrap();
        }
        settle(&mut peer, |peer| {
            peer.tabs.iter().all(|entry| {
                &*entry.label == theirs || peer.state(entry.id).unwrap().info.is_some()
            })
        });
        let mut window = Window::new(peer, "d");
        window.may_fail = true;
        assert_eq!(shown(&mut window.local), format!("a {theirs} b c d e"));
        let alert = |window: &Window| match &window.app.modal {
            Some(Modal::Details(text, _)) => text.clone(),
            other => panic!("no alert: {other:?}"),
        };
        let both = "Another window keeps 2 tabs open: Stdin, c. Save or close them in that window.";
        let one = "Another window has the text of Stdin. Close it in that window.";

        // `c`, the last one, stays.
        window.command(Command::CloseTabsToLeft, |_, _| {});
        assert_eq!(alert(&window), both);
        assert_eq!(window.app.status.text(), "Closed 2 tabs");
        assert!(window.app.tab_close.is_none());
        window.command(Command::Cancel, |_, _| {});
        assert!(window.app.modal.is_none());
        assert_eq!(window.app.focus, Some(Control::Content));
        assert_eq!(shown(&mut window.local), format!("{theirs} c d e"));

        // Nothing is left that can be closed, and the tabs are where they were.
        window.command(Command::CloseTabsToLeft, |_, _| {});
        assert_eq!(alert(&window), both);
        assert_ne!(window.app.status.text(), TABS_CHANGED);
        window.command(Command::Cancel, |_, _| {});

        // `e`, the last one, is closed.
        open_at(&mut window.app, theirs);
        let all: Vec<_> = window.app.screen.tabs.iter().map(|tab| tab.id).collect();
        check(&mut window.app, &all);
        window.app.focus = Some(Control::TabsButton(Button::Close));
        window.command(Command::Activate, |_, _| {});
        assert_eq!(alert(&window), both);
        assert_eq!(shown(&mut window.local), format!("{theirs} c"));
        window.command(Command::Cancel, |_, _| {});
        let kept = tab(&window.local, theirs);
        assert_eq!(current(&window.app), Some(Row::Tab(kept)));
        assert_eq!(checked(&window.app).len(), 2);

        // On its own, a tab is refused with the reason.
        window.command(Command::Cancel, |_, _| {});
        window.press(theirs, Button::Close, |_, _| {});
        assert_eq!(alert(&window), one);
        assert_eq!(window.app.status.text(), one);
        window.command(Command::Cancel, |_, _| {});
        assert_eq!(current(&window.app), Some(Row::Tab(kept)));
        assert_ne!(window.app.status.text(), one);
        assert_eq!(fs::read_to_string(root.path().join("c")).unwrap(), "c\n");
    }

    /// C13: a pin or a close that fails says so in an alert and in the status row,
    /// and once the user has gone on from it nothing says so any more.
    #[test]
    fn a_refused_change_is_not_the_message_of_a_tab() {
        let root = tempfile::tempdir().unwrap();
        let fail = Arc::new(FailPublish(AtomicBool::default()));
        let mut local = window(&Options {
            faults: Some(fail.clone()),
            ..options(&root)
        });
        open(&mut local, &root, "ab");
        let mut window = Window::new(local, "a");
        window.may_fail = true;
        let before = window.app.status.text().to_owned();
        let error = "injected publish failure";

        fail.0.store(true, Ordering::Release);
        for command in [Command::TogglePinTab, Command::CloseTab] {
            window.command(command, |_, _| {});
            assert!(matches!(&window.app.modal, Some(Modal::Details(text, _)) if text == error));
            assert_eq!(window.app.status.text(), error);
            window.command(Command::Cancel, |_, _| {});
            assert_eq!(window.app.status.text(), before);
        }

        fail.0.store(false, Ordering::Release);
        window.command(Command::TogglePinTab, |_, _| {});
        assert_eq!(shown(&mut window.local), "*a b");
        assert_eq!(window.app.status.text(), "Pinned a");
        window.command(Command::Move(Movement::Right, false), |_, _| {});
        assert_eq!(window.app.status.text(), before);
    }

    /// C11: a stream tab asks its own question and is gone as soon as that is
    /// answered. It is counted like the others.
    #[test]
    fn a_stream_tab_in_a_batch_is_counted() {
        // `~` is the stream.
        for (tabs, message) in [
            ("~ba", "Closed 2 tabs"),
            ("b~a", "Closed 2 tabs"),
            ("~a", "Closed 1 tab"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let mut local = window(&options(&root));
            let mut writers = Vec::new();
            for name in tabs.chars() {
                if name == '~' {
                    writers.push(stream(&mut local));
                } else {
                    open(&mut local, &root, &name.to_string());
                }
            }
            let mut window = Window::new(local, "a");
            window.command(Command::CloseTabsToLeft, |_, _| {});
            assert!(window.progress().is_some(), "{tabs}");
            window.app.focus = Some(Control::ConfirmDiscard);
            window.command(Command::Activate, |_, _| {});
            assert_eq!(shown(&mut window.local), "a");
            assert_eq!(window.app.status.text(), message, "{tabs}");
        }
    }

    /// C11, controlled ordering: after the batch began and before their turns
    /// another window pins one tab of the range and puts one into another
    /// group. Both stay open, and so does a tab that joined the section.
    #[test]
    fn a_batch_skips_tabs_that_left_the_section() {
        let root = tempfile::tempdir().unwrap();
        let options = options(&root);
        let mut local = window(&options);
        open(&mut local, &root, "abcdefg");
        // A skipped tab does not ask about its edits.
        local.switch_tab(tab(&local, "c")).unwrap();
        local.action(Action::Insert("mine ".into())).unwrap();
        new_group(&mut local, "abcde", "Docs");
        new_group(&mut local, "f", "Text");
        let all = "Docs:a Docs:b Docs:c Docs:d Docs:e Text:f g";
        let mut peer = window(&options);
        load_all(&mut peer);
        assert_eq!(shown(&mut peer), all);
        let mut window = Window::new(local, "a");
        let target = window.local.tab.screen.tab;
        let first = tab(&window.local, "b");
        let mut turns = Vec::new();
        window.command(Command::CloseTabsToRight, |_, action| {
            if let Action::GuardInSection(tab, ..) = action {
                turns.push(*tab);
            }
            // `b` was approved, and nothing else had its turn yet.
            if matches!(action, Action::RemoveTab(tab) if *tab == first) {
                let docs = PlaceTo::Group(group(&mut peer, "Docs").id);
                let text = PlaceTo::Group(group(&mut peer, "Text").id);
                place(&mut peer, "c", PlaceTo::Ungrouped);
                pin(&mut peer, "c");
                place(&mut peer, "d", text);
                place(&mut peer, "g", docs);
            }
        });
        assert_eq!(turns.len(), 4, "the range was fixed at the start");
        assert!(window.app.modal.is_none(), "{:?}", window.app.modal);
        let expected = "*c Docs:a Docs:g Text:f Text:d";
        assert_eq!(shown(&mut window.local), expected);
        assert_eq!(window.app.status.text(), "Closed 2 tabs");
        assert_eq!(window.local.tab.screen.tab, target);
        settle(&mut peer, |peer| {
            let scope = peer.session_scope();
            let open = |label| {
                peer.tabs
                    .iter()
                    .any(|tab| tab.scope == scope && &*tab.label == label)
            };
            !open("b") && !open("e")
        });
        assert_eq!(shown(&mut peer), expected);
    }

    /// C11: a tab that another window pins between its approval and its removal
    /// stays open and is not counted, in the middle of the range and at its end.
    #[test]
    fn an_approved_tab_that_moves_is_kept() {
        for (names, message) in [
            ("abc", "Closed 1 tab"),
            ("ab", "Tabs changed in another window."),
        ] {
            let root = tempfile::tempdir().unwrap();
            let options = options(&root);
            let mut local = window(&options);
            open(&mut local, &root, names);
            let mut peer = window(&options);
            load_all(&mut peer);
            let mut window = Window::new(local, "a");
            let b = tab(&window.local, "b");
            window.command(Command::CloseTabsToRight, |local, action| {
                if matches!(action, Action::RemoveTab(tab) if *tab == b) {
                    pin(&mut peer, "b");
                    settle(local, |local| {
                        local.row_placement(b) == Some(Placement::Pinned)
                    });
                }
            });
            assert_eq!(shown(&mut window.local), "*b a", "{names}");
            assert_eq!(window.app.status.text(), message, "{names}");
            assert!(window.app.tab_close.is_none());
        }
    }

    /// C11: a tab that is pinned elsewhere while its unsaved prompt is open is
    /// skipped when the prompt is answered, and keeps its edits.
    #[test]
    fn a_tab_that_moves_during_its_prompt_is_kept() {
        let root = tempfile::tempdir().unwrap();
        let options = options(&root);
        let mut local = window(&options);
        open(&mut local, &root, "abc");
        let mut peer = window(&options);
        load_all(&mut peer);
        local.switch_tab(tab(&local, "b")).unwrap();
        local.action(Action::Insert("mine ".into())).unwrap();
        let mut window = Window::new(local, "a");
        window.command(Command::CloseTabsToRight, |_, _| {});
        assert_eq!(window.progress(), Some((1, 2)));
        pin(&mut peer, "b");
        let b = tab(&window.local, "b");
        settle(&mut window.local, |local| {
            local.row_placement(b) == Some(Placement::Pinned)
        });
        window.show();
        window.app.focus = Some(Control::ConfirmDiscard);
        window.command(Command::Activate, |_, _| {});
        assert_eq!(shown(&mut window.local), "*b a");
        assert_eq!(window.app.status.text(), "Closed 1 tab");
        window.local.switch_tab(b).unwrap();
        assert_eq!(contents(&mut window.local), "mine b\n");
        // An ordinary close is not about the section: it closes the tab.
        window.show();
        window.command(Command::CloseTab, |_, _| {});
        window.app.focus = Some(Control::ConfirmDiscard);
        window.command(Command::Activate, |_, _| {});
        assert_eq!(shown(&mut window.local), "a");
    }

    /// Stage 08: a scratch closed because it sits in a section is saved to a
    /// file first. The section stays part of the close, which follows the tab
    /// to its new row.
    #[test]
    fn a_save_as_keeps_the_section_of_a_close() {
        let root = tempfile::tempdir().unwrap();
        let mut local = window(&options(&root));
        open(&mut local, &root, "a");
        local.action(Action::New).unwrap();
        local.action(Action::Insert("text".into())).unwrap();
        let scratch = local.tab.screen.tab.unwrap();
        let guard = |local: &Coordinator| {
            let guard = local.shared.as_ref().unwrap().close_guard.unwrap();
            let row = local.tabs.with_id(guard.tab);
            let row = row.unwrap().shared.as_ref().unwrap();
            assert!(guard.authority == row.authority());
            (guard.tab, guard.section, row.authority())
        };
        local
            .guard_in_section(scratch, Placement::Ungrouped, None)
            .unwrap();
        let before = guard(&local);
        assert_eq!(before.0, scratch);
        assert_eq!(before.1, Some(Placement::Ungrouped));
        let path = root.path().join("named");
        local.action(Action::Save(Some(path.clone()))).unwrap();
        saved(&mut local);
        assert_eq!(local.tab.screen.path, Some(path));
        let after = guard(&local);
        assert_eq!((after.0, after.1), (before.0, before.1));
        assert!(after.2 != before.2, "the tab has another row now");
    }

    /// C7: **Ungroup All** and **Unpin All** take every tab the section has in
    /// the catalog, also one that this window has not seen there yet. The pane
    /// goes on with the first of them highlighted.
    #[test]
    fn a_dissolved_section_includes_unseen_tabs() {
        for (heading, button, expected, first) in [
            ("Docs", Button::UngroupAll, "*a b c e d", "b"),
            ("Pinned", Button::UnpinAll, "Docs:b Docs:c a e d", "a"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let options = options(&root);
            let mut local = window(&options);
            open(&mut local, &root, "abcde");
            pin(&mut local, "a");
            let docs = new_group(&mut local, "bc", "Docs");
            let mut peer = window(&options);
            load_all(&mut peer);
            let mut window = Window::new(local, "d");
            window.press(heading, button, |_, action| {
                assert!(matches!(action, Action::Placement(_)));
                if heading == "Docs" {
                    place(&mut peer, "e", PlaceTo::Group(docs));
                } else {
                    pin(&mut peer, "e");
                }
            });
            assert_eq!(shown(&mut window.local), expected);
            assert_eq!(current(&window.app), Some(row(&window.app, first)));
        }
    }

    /// C7: **Close Group** closes the tabs the group had when it was pressed.
    /// One that another window adds meanwhile stays, and the group with it.
    #[test]
    fn close_group_spares_a_later_tab() {
        for late in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let options = options(&root);
            let mut local = window(&options);
            open(&mut local, &root, "abcd");
            let docs = new_group(&mut local, "ab", "Docs");
            let mut peer = window(&options);
            load_all(&mut peer);
            let mut window = Window::new(local, "c");
            let mut first = true;
            window.press("Docs", Button::CloseGroup, |_, action| {
                assert!(!matches!(action, Action::Guard(_)));
                if late && std::mem::take(&mut first) {
                    place(&mut peer, "d", PlaceTo::Group(docs));
                }
            });
            // A finished close leaves the pane and reports nothing.
            assert!(window.app.modal.is_none() && window.app.tab_close.is_none());
            let d = tab(&window.local, "d");
            let (expected, placement) = if late {
                ("Docs:d c", Placement::Group(docs))
            } else {
                ("c d", Placement::Ungrouped)
            };
            settle(&mut window.local, |local| {
                local.row_placement(d) == Some(placement)
                    && local.viewed_groups().len() == usize::from(late)
            });
            assert_eq!(shown(&mut window.local), expected);
        }
    }

    /// C6, C7, C12: a close that the user stops returns to the pane as it was,
    /// with the tabs that are left. One that goes on ends in the editor.
    #[test]
    fn a_stopped_close_returns_to_the_pane() {
        for checked in [false, true] {
            for cancel in [true, false] {
                let root = tempfile::tempdir().unwrap();
                let mut local = window(&options(&root));
                open(&mut local, &root, "abcde");
                new_group(&mut local, "abc", "Docs");
                local.switch_tab(tab(&local, "b")).unwrap();
                local.action(Action::Insert("mine ".into())).unwrap();
                let mut window = Window::new(local, "e");
                let (heading, button) = if checked {
                    ("Docs", Button::Close)
                } else {
                    ("Docs", Button::CloseGroup)
                };
                open_at(&mut window.app, heading);
                if checked {
                    let tabs = ["a", "b", "d"].map(|label| tab(&window.local, label));
                    check(&mut window.app, &tabs);
                }
                window.app.focus = Some(Control::TabsButton(button));
                window.command(Command::Activate, |_, _| {});
                assert_eq!(window.progress(), Some((2, 3)));
                assert_eq!(shown(&mut window.local), "Docs:b Docs:c d e");
                if !cancel {
                    window.app.focus = Some(Control::ConfirmDiscard);
                    window.command(Command::Activate, |_, _| {});
                    let left = if checked { "Docs:c e" } else { "d e" };
                    assert_eq!(shown(&mut window.local), left);
                    assert!(window.app.modal.is_none() && window.app.tab_close.is_none());
                    continue;
                }
                window.command(Command::Cancel, |_, _| {});
                assert_eq!(shown(&mut window.local), "Docs:b Docs:c d e");
                assert!(window.app.tab_close.is_none());
                let [b, d] = ["b", "d"].map(|label| tab(&window.local, label));
                let app = &window.app;
                if checked {
                    assert_eq!(current(app), Some(Row::Tab(b)));
                    assert_eq!(tabs::tests::checked(app), [b, d]);
                } else {
                    assert_eq!(current(app), Some(row(app, "Docs")));
                    assert_eq!(tabs::tests::checked(app), []);
                }
            }
        }
    }

    /// C4: the pane switches to a tab in a collapsed group, which expands it.
    #[test]
    fn switching_from_the_pane_expands_the_group() {
        let root = tempfile::tempdir().unwrap();
        let mut local = window(&options(&root));
        open(&mut local, &root, "abc");
        let docs = new_group(&mut local, "ab", "Docs");
        let mut window = Window::new(local, "c");
        collapse(&mut window.local, docs, true);
        window.show();
        assert_eq!(collapsed(&window.local), [true]);
        open_at(&mut window.app, "b");
        window.command(Command::Activate, |_, _| {});
        assert!(window.app.modal.is_none());
        assert_eq!(collapsed(&window.local), [false]);
        let b = tab(&window.local, "b");
        assert_eq!(window.local.tab.screen.tab, Some(b));
    }

    /// C6, C11: placement changes made from the pane, for the highlighted tab
    /// and for checked ones, keep the pane open and are reported.
    #[test]
    fn the_pane_places_tabs() {
        let root = tempfile::tempdir().unwrap();
        let mut local = window(&options(&root));
        open(&mut local, &root, "abcd");
        let mut window = Window::new(local, "d");
        for (highlighted, checked, button, message, expected) in [
            ("b", "", Button::Pin, "Pinned b", "*b a c d"),
            ("d", "ac", Button::Pin, "Pinned 2 tabs", "*b *a *c d"),
            ("a", "", Button::Unpin, "Unpinned a", "*b *c a d"),
            ("a", "bc", Button::Unpin, "Unpinned 2 tabs", "b c a d"),
            (
                "a",
                "bc",
                Button::AddToGroup,
                "Created Docs with 2 tabs",
                "Docs:b Docs:c a d",
            ),
            (
                "c",
                "",
                Button::Ungroup,
                "Removed c from Docs",
                "Docs:b c a d",
            ),
            (
                "a",
                "",
                Button::AddToGroup,
                "Added a to Docs",
                "Docs:b Docs:a c d",
            ),
            ("d", "ab", Button::Ungroup, "Ungrouped 2 tabs", "b a c d"),
        ] {
            open_at(&mut window.app, highlighted);
            let tabs = checked
                .chars()
                .map(|label| tab(&window.local, &label.to_string()));
            let mut tabs: Vec<_> = tabs.collect();
            if !tabs.is_empty() {
                check(&mut window.app, &tabs);
            }
            window.app.focus = Some(Control::TabsButton(button));
            window.command(Command::Activate, |_, _| {});
            if button == Button::AddToGroup {
                if message.starts_with("Created") {
                    let layout = window.layout();
                    window.app.input(Input::Text("Docs".into()), &layout);
                }
                window.command(Command::Activate, |_, _| {});
            }
            assert_eq!(window.app.status.text(), message);
            assert_eq!(shown(&mut window.local), expected);
            assert_eq!(current(&window.app), Some(row(&window.app, highlighted)));
            tabs.sort_unstable_by_key(|id| id.0);
            assert_eq!(tabs::tests::checked(&window.app), tabs);
        }
    }

    /// C14: a group is renamed from its row. Another window's name comes first,
    /// and a group that another window dissolved closes the dialog.
    #[test]
    fn a_group_is_renamed_from_the_pane() {
        let root = tempfile::tempdir().unwrap();
        let options = options(&root);
        let mut local = window(&options);
        open(&mut local, &root, "abc");
        let docs = new_group(&mut local, "a", "Docs");
        let mut peer = window(&options);
        load_all(&mut peer);
        let session = local.session_scope().unwrap();
        let peer_renames = |peer: &mut Coordinator, from: &str, to: &str| {
            let request = PlacementRequest::RenameGroup {
                session,
                id: docs,
                expected_name: from.into(),
                name: to.into(),
                gate: None,
            };
            peer.action(Action::Placement(request)).unwrap();
        };
        let mut window = Window::new(local, "c");
        let ask = |window: &mut Window, name: &str, before: &mut dyn FnMut()| {
            let layout = window.layout();
            window.app.input(Input::Text(name.into()), &layout);
            window.command(Command::Activate, |_, _| before());
        };
        for (from, to) in [("Docs", "Text"), ("Text", "TEXT")] {
            window.press(from, Button::RenameGroup, |_, _| {});
            ask(&mut window, to, &mut || {});
            assert_eq!(window.app.status.text(), format!("Renamed {from} to {to}"));
            assert_eq!(current(&window.app), Some(row(&window.app, to)));
        }

        window.press("TEXT", Button::RenameGroup, |_, _| {});
        ask(&mut window, "Mine", &mut || {
            peer_renames(&mut peer, "TEXT", "Theirs")
        });
        assert!(matches!(window.app.modal, Some(Modal::RenameGroup(_))));
        assert_eq!(
            window.app.field_error.as_deref(),
            Some("Group was renamed in another window.")
        );
        // With the name that the group has now, it goes through.
        settle(&mut window.local, |local| {
            local.viewed_groups()[0].name == "Theirs"
        });
        window.show();
        ask(&mut window, "Mine", &mut || {});
        assert_eq!(window.app.status.text(), "Renamed Theirs to Mine");
        assert_eq!(shown(&mut window.local), "Mine:a b c");

        window.press("Mine", Button::RenameGroup, |_, _| {});
        ask(&mut window, "Late", &mut || {
            let section = Section::Group(docs);
            let request = PlacementRequest::Dissolve {
                session,
                section,
                gate: None,
            };
            peer.action(Action::Placement(request)).unwrap();
        });
        assert!(matches!(window.app.modal, Some(Modal::Tabs(_))));
        assert_eq!(window.app.status.text(), "That group no longer exists.");
        settle(&mut window.local, |local| local.viewed_groups().is_empty());
        window.show();
        assert_eq!(shown(&mut window.local), "a b c");
        assert_eq!(current(&window.app), Some(row(&window.app, "a")));
    }

    /// Stage 07, C8: **Close Tabs to the Left** and **Right** for a tab that is
    /// not active. When they close the active tab, the window shows the menu's
    /// tab. Otherwise the active tab stays, and a collapsed group collapsed.
    #[test]
    fn closing_beside_a_tab_that_is_not_active() {
        const LEFT: Item = Item::CloseToLeft;
        const RIGHT: Item = Item::CloseToRight;
        for (target, item, active, folded, expected, then, message) in [
            (
                "c",
                RIGHT,
                "e",
                false,
                "Docs:b Docs:c a f g h",
                "c",
                "Closed 2 tabs",
            ),
            (
                "c",
                RIGHT,
                "d",
                false,
                "Docs:b Docs:c a f g h",
                "c",
                "Closed 2 tabs",
            ),
            (
                "d",
                LEFT,
                "b",
                false,
                "Docs:d Docs:e a f g h",
                "d",
                "Closed 2 tabs",
            ),
            (
                "c",
                RIGHT,
                "g",
                false,
                "Docs:b Docs:c a f g h",
                "g",
                "Closed 2 tabs",
            ),
            (
                "c",
                RIGHT,
                "b",
                false,
                "Docs:b Docs:c a f g h",
                "b",
                "Closed 2 tabs",
            ),
            (
                "c",
                RIGHT,
                "g",
                true,
                "Docs:b Docs:c a f g h",
                "g",
                "Closed 2 tabs",
            ),
            (
                "d",
                LEFT,
                "a",
                true,
                "Docs:d Docs:e a f g h",
                "a",
                "Closed 2 tabs",
            ),
            (
                "f",
                RIGHT,
                "h",
                false,
                "Docs:b Docs:c Docs:d Docs:e a f",
                "f",
                "Closed 2 tabs",
            ),
            (
                "f",
                LEFT,
                "a",
                true,
                "Docs:b Docs:c Docs:d Docs:e f g h",
                "f",
                "Closed 1 tab",
            ),
            (
                "f",
                LEFT,
                "b",
                false,
                "Docs:b Docs:c Docs:d Docs:e f g h",
                "b",
                "Closed 1 tab",
            ),
        ] {
            for in_pane in [false, true] {
                if folded && !in_pane && target != "f" {
                    continue; // It has no heading.
                }
                let root = tempfile::tempdir().unwrap();
                let mut local = window(&options(&root));
                open(&mut local, &root, "abcdefgh");
                let docs = new_group(&mut local, "bcde", "Docs");
                let mut window = Window::new(local, active);
                if folded {
                    collapse(&mut window.local, docs, true);
                    window.show();
                }
                window.choose(target, item, in_pane, |_, _| {});
                let case = format!("{target} {item:?} {active} {in_pane}");
                assert_eq!(shown(&mut window.local), expected, "{case}");
                let then = tab(&window.local, then);
                assert_eq!(window.local.tab.screen.tab, Some(then), "{case}");
                assert_eq!(collapsed(&window.local), [folded], "{case}");
                assert_eq!(window.app.status.text(), message, "{case}");
                assert!(window.app.modal.is_none() && window.app.tab_close.is_none());
                window.layout();
                assert_eq!(window.app.focus, Some(Control::Content));
            }
        }
    }

    /// Stage 07, C8: the menu's tab is shown also when the active tab asked
    /// about its edits. A cancelled close goes back to the menu's opener, and
    /// the tabs that are left stay.
    #[test]
    fn a_menu_close_asks_about_unsaved_tabs() {
        for in_pane in [false, true] {
            for cancel in [true, false] {
                let root = tempfile::tempdir().unwrap();
                let mut local = window(&options(&root));
                open(&mut local, &root, "abcde");
                new_group(&mut local, "abcd", "Docs");
                local.switch_tab(tab(&local, "d")).unwrap();
                local.action(Action::Insert("mine ".into())).unwrap();
                let mut window = Window::new(local, "d");
                window.choose("b", Item::CloseToRight, in_pane, |_, _| {});
                assert_eq!(window.progress(), Some((2, 2)));
                assert_eq!(shown(&mut window.local), "Docs:a Docs:b Docs:d e");
                if cancel {
                    window.command(Command::Cancel, |_, _| {});
                    assert_eq!(shown(&mut window.local), "Docs:a Docs:b Docs:d e");
                    let d = tab(&window.local, "d");
                    assert_eq!(window.local.tab.screen.tab, Some(d));
                } else {
                    window.app.focus = Some(Control::ConfirmDiscard);
                    window.command(Command::Activate, |_, _| {});
                    assert_eq!(shown(&mut window.local), "Docs:a Docs:b e");
                    let b = tab(&window.local, "b");
                    assert_eq!(window.local.tab.screen.tab, Some(b));
                    assert_eq!(window.app.status.text(), "Closed 2 tabs");
                }
                assert!(window.app.tab_close.is_none());
                if cancel && in_pane {
                    assert_eq!(current(&window.app), Some(row(&window.app, "b")));
                } else {
                    assert!(window.app.modal.is_none());
                    window.layout();
                    assert_eq!(window.app.focus, Some(Control::Content));
                }
            }
        }
    }

    /// Stage 07, C8: the tab beside which a batch closes is shown when the batch
    /// closes the active tab, unless it is hidden by then. When the active tab
    /// goes in another way, during the batch or after it, a neighbor is shown.
    #[test]
    fn a_batch_shows_its_tab_only_for_its_own_close() {
        for (case, expected) in [
            ("closed by the batch", "a"),
            ("the tab was hidden meanwhile", "e"),
            ("closed in another way meanwhile", "f"),
            ("closed later, after the batch was cancelled", "f"),
            ("closed later, in another way", "f"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let mut local = window(&options(&root));
            open(&mut local, &root, "abcdef");
            let docs = new_group(&mut local, "abcd", "Docs");
            let text = new_group(&mut local, "f", "Text");
            assert_eq!(shown(&mut local), "Docs:a Docs:b Docs:c Docs:d Text:f e");
            let [a, d] = ["a", "d"].map(|label| tab(&local, label));
            local.switch_tab(d).unwrap();
            local
                .action(Action::GuardInSection(d, Placement::Group(docs), Some(a)))
                .unwrap();
            match case {
                "closed by the batch" => local.action(Action::RemoveTab(d)).unwrap(),
                "the tab was hidden meanwhile" => {
                    place(&mut local, "a", PlaceTo::Group(text));
                    collapse(&mut local, text, true);
                    local.action(Action::RemoveTab(d)).unwrap();
                }
                "closed in another way meanwhile" => local.remove_tab(d).unwrap(),
                "closed later, after the batch was cancelled" => {
                    local.action(Action::CancelGuard).unwrap();
                    local.action(Action::Guard(After::Close(d))).unwrap();
                    local.action(Action::RemoveTab(d)).unwrap();
                }
                _ => {
                    local.action(Action::CancelGuard).unwrap();
                    local.remove_tab(d).unwrap();
                }
            }
            let expected = tab(&local, expected);
            assert_eq!(local.tab.screen.tab, Some(expected), "{case}");
        }
    }

    /// Stage 07, C8: a stream tab is gone as soon as its question is answered.
    /// The batch shows its tab in place of that one too.
    #[test]
    fn a_batch_that_closes_a_stream_shows_its_tab() {
        let root = tempfile::tempdir().unwrap();
        let mut local = window(&options(&root));
        open(&mut local, &root, "abc");
        let docs = new_group(&mut local, "ab", "Docs");
        let (live, writer) = stream(&mut local);
        let request = PlacementRequest::Place {
            session: local.session_scope().unwrap(),
            tabs: vec![(live, Placement::Ungrouped)],
            to: PlaceTo::Group(docs),
            gate: None,
        };
        local.action(Action::Placement(request)).unwrap();
        let mut window = Window::new(local, "c");
        window.local.switch_tab(live).unwrap();
        window.show();
        window.choose("a", Item::CloseToRight, false, |_, _| {});
        assert_eq!(window.progress(), Some((2, 2)));
        window.app.focus = Some(Control::ConfirmDiscard);
        window.command(Command::Activate, |_, _| {});
        assert_eq!(shown(&mut window.local), "Docs:a c");
        let a = tab(&window.local, "a");
        assert_eq!(window.local.tab.screen.tab, Some(a));
        assert_eq!(window.app.status.text(), "Closed 2 tabs");
        drop(writer);
    }

    /// Stage 07, C7: the strip's menu changes tabs and groups while another tab
    /// is active, which stays so.
    #[test]
    fn the_strip_menu_changes_other_tabs() {
        let root = tempfile::tempdir().unwrap();
        let mut local = window(&options(&root));
        open(&mut local, &root, "abcd");
        let mut window = Window::new(local, "d");
        let button = Item::Button;
        for (target, item, message, expected) in [
            ("b", button(Button::Pin), "Pinned b", "*b a c d"),
            ("b", button(Button::Unpin), "Unpinned b", "b a c d"),
            (
                "a",
                button(Button::AddToGroup),
                "Created Docs with a",
                "Docs:a b c d",
            ),
            (
                "c",
                button(Button::AddToGroup),
                "Added c to Docs",
                "Docs:a Docs:c b d",
            ),
            (
                "a",
                button(Button::Ungroup),
                "Removed a from Docs",
                "Docs:c a b d",
            ),
            (
                "Docs",
                button(Button::RenameGroup),
                "Renamed Docs to Text",
                "Text:c a b d",
            ),
            ("Text", Item::Toggle, "", "Text:c a b d"),
            (
                "Text",
                button(Button::UngroupAll),
                "Ungrouped Text",
                "c a b d",
            ),
            ("a", button(Button::Close), "", "c b d"),
        ] {
            window.choose(target, item, false, |_, _| {});
            if let Item::Button(Button::AddToGroup | Button::RenameGroup) = item {
                assert!(window.app.modal.is_some(), "{message}");
                let layout = window.layout();
                if message.starts_with("Created") {
                    window.app.input(Input::Text("Docs".into()), &layout);
                } else if message.starts_with("Renamed") {
                    window.app.input(Input::Text("Text".into()), &layout);
                }
                window.command(Command::Activate, |_, _| {});
            }
            if !message.is_empty() {
                assert_eq!(window.app.status.text(), message);
            }
            assert_eq!(shown(&mut window.local), expected, "{target} {item:?}");
            assert!(window.app.modal.is_none(), "{:?}", window.app.modal);
            assert_eq!(window.app.focus, Some(Control::Content));
            let d = tab(&window.local, "d");
            assert_eq!(window.local.tab.screen.tab, Some(d));
            let folded = item == Item::Toggle;
            assert!(collapsed(&window.local).iter().all(|now| *now == folded));
        }
    }

    /// Stage 07, C9: another window's change to the menu's tab closes the menu.
    #[test]
    fn a_change_in_another_window_closes_the_menu() {
        for in_pane in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let options = options(&root);
            let mut local = window(&options);
            open(&mut local, &root, "abc");
            let mut peer = window(&options);
            load_all(&mut peer);
            let mut window = Window::new(local, "a");
            open_for(&mut window.app, "b", in_pane);
            pin(&mut peer, "c");
            settle(&mut window.local, |local| {
                local.tabs.iter().any(|tab| {
                    &*tab.label == "c" && {
                        let placed = local.shown_placement(tab);
                        placed == Placement::Pinned
                    }
                })
            });
            window.show();
            assert!(matches!(window.app.modal, Some(Modal::TabMenu(_))));
            place(&mut peer, "b", PlaceTo::Pinned);
            settle(&mut window.local, |local| {
                let mut tabs = local.tabs.iter();
                tabs.any(|tab| {
                    &*tab.label == "b" && local.shown_placement(tab) == Placement::Pinned
                })
            });
            window.show();
            if in_pane {
                assert_eq!(current(&window.app), Some(row(&window.app, "b")));
            } else {
                assert!(window.app.modal.is_none());
            }
        }
    }
}
