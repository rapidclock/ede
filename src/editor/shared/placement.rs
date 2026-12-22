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
    recovery::{
        catalog::{
            Group, Placement,
            groups::DisplayOrder,
            registry::{PlaceBatch, PlaceTab, PlaceTo, PlacementError, Section},
        },
        profile::transact_request,
    },
};
use std::collections::{HashMap, HashSet};

/// How long after a change the collapsed groups are saved.
const SAVE_DELAY: Duration = Duration::from_secs(1);

/// A change to pins or groups that the user asked for. The status row reports
/// what was done or why it was refused.
#[derive(Clone, Debug)]
pub(crate) enum PlacementRequest {
    /// Pin the tab, or unpin it when it is pinned.
    TogglePin(TabId),
    /// Put tabs somewhere else, each from where the user saw it.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the group chooser is the first to send it")
    )]
    Place {
        session: Id,
        tabs: Vec<(TabId, Placement)>,
        to: PlaceTo,
    },
    /// Unpin or ungroup every tab of a section.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the Tabs pane is the first to send it")
    )]
    Dissolve { session: Id, section: Section },
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the Tabs pane is the first to send it")
    )]
    RenameGroup {
        session: Id,
        id: Id,
        expected_name: String,
        name: String,
    },
    /// Collapse or expand a group in this window.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the tab strip is the first to send it")
    )]
    Collapse {
        session: Id,
        id: Id,
        collapsed: bool,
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
            Self::TogglePin(_) | Self::Dissolve { .. } | Self::Collapse { .. } => 0,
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
    /// was saved, and a deleted one is forgotten.
    fn adopt(&mut self, groups: &[Group]) {
        let own = std::mem::take(&mut self.groups);
        self.saved
            .retain(|id, _| groups.iter().any(|group| group.id == *id));
        self.groups = groups.to_vec();
        for group in &mut self.groups {
            match own.iter().find(|own| own.id == group.id) {
                Some(own) => group.collapsed = own.collapsed,
                None => {
                    self.saved.insert(group.id, group.collapsed);
                }
            }
        }
    }

    fn collapse(&mut self, id: Id, collapsed: bool) {
        if let Some(group) = self.groups.iter_mut().find(|group| group.id == id) {
            group.collapsed = collapsed;
            self.due = Some(Instant::now() + SAVE_DELAY);
        }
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
    /// Change pins or groups for the user, and report the outcome in the
    /// status row. Only a storage failure is an error.
    pub(in crate::editor) fn change_placement(
        &mut self,
        request: PlacementRequest,
    ) -> Result<(), Error> {
        if let PlacementRequest::Collapse {
            session,
            id,
            collapsed,
        } = request
        {
            if let Some(groups) = self
                .shared
                .as_mut()
                .and_then(|shared| shared.groups.get_mut(&session))
            {
                groups.collapse(id, collapsed);
            }
            return Ok(());
        }
        let Some(session) = self.session_scope() else {
            self.tab.screen.message = NEEDS_SESSION.into();
            return Ok(());
        };
        let result = self
            .placement_change(session, request)
            .and_then(|(change, report)| {
                let (groups, created) = self.publish_placement(session, change)?;
                Ok(report.text(&groups, created))
            });
        match result {
            Ok(text) => self.tab.screen.message = text,
            Err(error) if PlacementError::matches(&error) => {
                self.tab.screen.message = error.to_string();
                // The refusal may be news to this window: catch up now.
                if let Some(shared) = &mut self.shared {
                    shared.refresh_after_publication();
                }
            }
            Err(error) => return Err(error.into()),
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
            PlacementRequest::Place { session, tabs, to } => {
                current(session)?;
                self.place_change(viewed, &tabs, to)
            }
            PlacementRequest::Dissolve { session, section } => {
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
            PlacementRequest::Collapse { .. } => unreachable!("handled without the catalog"),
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
            let entry = self.tabs.iter().find(|entry| entry.id == tab);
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
            .iter()
            .find(|entry| entry.id == tab && entry.scope == Some(session))
            .ok_or(PlacementError::Changed)?;
        // A saved-version comparison is private to this window, and a new
        // tab's row may not be committed yet.
        let attached = entry.shared.as_ref().ok_or(PlacementError::Private)?;
        Ok(&attached.row)
    }

    fn group_name(&self, session: Id, id: Id) -> String {
        self.shared
            .as_ref()
            .and_then(|shared| shared.groups.get(&session))
            .and_then(|groups| groups.groups.iter().find(|group| group.id == id))
            .map_or_else(String::new, |group| group.name.clone())
    }

    /// Publish a change and show its result at once, without waiting for the
    /// next observation. Returns the session's groups and the created one.
    fn publish_placement(
        &mut self,
        session: Id,
        change: Change,
    ) -> io::Result<(Vec<Group>, Option<Id>)> {
        let shared = self.shared.as_mut().expect("a session has a profile");
        let (created, view) = shared.profile.call(move |registry| {
            let request = Id::fresh()?;
            transact_request(registry, request, change)?;
            // The change is made; if it cannot be read back now, the next
            // observation shows it.
            let view = registry.snapshot(Some(session), None).ok().flatten();
            Ok((registry.published_group(request).ok(), view))
        })?;
        shared.refresh_after_publication();
        let Some(view) = view else {
            return Ok((Vec::new(), created));
        };
        let standing = self.standing(session, &[]);
        for row in &view.tabs {
            if let Some(attached) = self
                .tabs
                .iter_mut()
                .filter_map(|tab| tab.shared.as_mut())
                .find(|attached| attached.row.id == row.id)
            {
                attached.adopt_placement(row);
            }
        }
        self.adopt_groups(session, &view.groups);
        self.arrange(session, &standing);
        Ok((view.groups, created))
    }

    pub(super) fn adopt_groups(&mut self, session: Id, groups: &[Group]) {
        if let Some(shared) = &mut self.shared {
            shared.groups.entry(session).or_default().adopt(groups);
        }
    }

    /// Where the session's tabs stand, before their rows change. `staged` tabs
    /// were only just admitted, so they do not stand anywhere yet.
    pub(super) fn standing(&self, session: Id, staged: &[TabId]) -> Standing {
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
        for (n, id) in sequence.iter().enumerate() {
            let from = positions[n..]
                .iter()
                .copied()
                .find(|index| self.tabs[*index].id == *id)
                .expect("the sequence holds the session's tabs");
            self.tabs.swap(positions[n], from);
        }
        // A search across tabs reports them in the order they had.
        let old = before.iter().map(|(id, _)| id);
        let kept = old.filter(|id| sequence.contains(id));
        let known = |id: &&TabId| before.iter().any(|(old, _)| old == *id);
        if !kept.eq(sequence.iter().filter(known)) {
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
        let scope = self.session_scope();
        self.viewed_groups()
            .iter()
            .filter_map(|group| {
                let tabs = self
                    .tabs
                    .iter()
                    .filter(|tab| tab.scope == scope)
                    .filter_map(|tab| tab.shared.as_ref())
                    .filter(|tab| tab.row.placement == Placement::Group(group.id))
                    .count();
                (tabs > 0).then(|| GroupSummary {
                    id: group.id,
                    name: group.name.as_str().into(),
                    color: group.color,
                    tabs,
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
    /// leaves the session or quits.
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
        match shared
            .profile
            .call(move |registry| transact(registry, Change::GroupView { session, collapsed }))
        {
            Ok(_) => groups.saved = flags.into_iter().collect(),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                groups.due = Some(Instant::now() + SAVE_DELAY);
            }
            // The session was closed, and its groups with it.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                shared.groups.remove(&session);
            }
            Err(error) => {
                self.tab.screen.message = format!("Collapsed groups were not saved: {error}");
            }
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
        _ => format!("{} tabs", names.len()),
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
    let mut anchor = None;
    for (id, _) in before {
        if staying.contains(id) {
            anchor = Some(*id);
        } else if now.contains(&(*id, None)) {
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
    // Where the tab after this one stood, once there is a staying one.
    let mut next = None;
    for (index, (id, ..)) in ungrouped.iter().enumerate().rev() {
        let known = |(old, was): &(TabId, Option<Placement>)| old == id && was.is_some();
        match before.iter().position(known) {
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
mod tests {
    use super::*;
    use crate::{
        document::{FaultInjector, IoPoint},
        editor::{
            shared::tests::{settle, window},
            tests::{contents, saved},
        },
        recovery::catalog::groups::COLORS,
    };
    use std::{
        fs,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc::sync_channel,
        },
    };

    fn options(root: &tempfile::TempDir) -> Options {
        Options {
            root: root.path().join("state"),
            ..Default::default()
        }
    }

    /// Open a file for each letter and wait until all are loaded.
    fn open(local: &mut Coordinator, root: &tempfile::TempDir, names: &str) {
        for name in names.chars().map(String::from) {
            let path = root.path().join(&name);
            fs::write(&path, format!("{name}\n")).unwrap();
            local.open_and_switch(&path).unwrap();
        }
        settle(local, loaded);
    }

    fn loaded(local: &Coordinator) -> bool {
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

    fn tab(local: &Coordinator, label: &str) -> TabId {
        let scope = local.session_scope();
        let mut tabs = local.tabs.iter().filter(|tab| tab.scope == scope);
        tabs.find(|tab| &*tab.label == label).unwrap().id
    }

    /// The screen's tabs in order: `*a` is pinned, `Docs:b` is in a group.
    fn shown(local: &mut Coordinator) -> String {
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

    fn group(local: &mut Coordinator, name: &str) -> GroupSummary {
        local.summarize();
        let groups = &local.tab.screen.groups;
        groups
            .iter()
            .find(|group| &*group.name == name)
            .unwrap()
            .clone()
    }

    fn pin(local: &mut Coordinator, label: &str) {
        let request = PlacementRequest::TogglePin(tab(local, label));
        local.action(Action::Placement(request)).unwrap();
    }

    fn place(local: &mut Coordinator, labels: &str, to: PlaceTo) {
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
        };
        local.action(Action::Placement(request)).unwrap();
    }

    fn new_group(local: &mut Coordinator, labels: &str, name: &str) -> Id {
        let to = PlaceTo::NewGroup {
            name: name.into(),
            color: 0,
        };
        place(local, labels, to);
        group(local, name.trim()).id
    }

    fn collapse(local: &mut Coordinator, id: Id, collapsed: bool) {
        let request = PlacementRequest::Collapse {
            session: local.session_scope().unwrap(),
            id,
            collapsed,
        };
        local.action(Action::Placement(request)).unwrap();
    }

    /// This window's collapsed flags of the viewed session.
    fn collapsed(local: &Coordinator) -> Vec<bool> {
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

    /// Make a waiting save of the collapsed groups due now.
    fn elapse(local: &mut Coordinator) {
        for groups in local.shared.as_mut().unwrap().groups.values_mut() {
            if let Some(due) = &mut groups.due {
                assert!(*due > Instant::now(), "the save is delayed");
                *due = Instant::now();
            }
        }
        local.poll_shared().unwrap();
    }

    fn quit(mut local: Coordinator) {
        local.action(Action::FinishQuit).unwrap();
        settle(&mut local, |local| local.quit_ready);
    }

    /// Fails the directory sync of the next publication after it is armed, so
    /// the publication has to be resolved by its receipt.
    #[derive(Debug, Default)]
    struct FailSync {
        armed: AtomicBool,
        renamed: AtomicBool,
    }

    impl FaultInjector for FailSync {
        fn check(&self, point: IoPoint) -> io::Result<()> {
            if point == IoPoint::Publish && self.armed.swap(false, Ordering::AcqRel) {
                self.renamed.store(true, Ordering::Release);
            }
            if point == IoPoint::DirectorySync && self.renamed.swap(false, Ordering::AcqRel) {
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
        pin(&mut local, "c");
        assert_eq!(local.tab.screen.message, "Pinned c");
        assert_eq!(shown(&mut local), "*c a b");
        assert_eq!(local.tab.screen.tab, active);
        pin(&mut local, "b");
        assert_eq!(shown(&mut local), "*c *b a");
        pin(&mut local, "c");
        assert_eq!(local.tab.screen.message, "Unpinned c");
        assert_eq!(shown(&mut local), "*b c a", "first of the others");
        // Previous and Next tab follow the order that is shown.
        local.switch_tab(tab(&local, "b")).unwrap();
        local.action(Action::CycleTab(false)).unwrap();
        assert_eq!(local.tab.screen.tab, Some(tab(&local, "c")));
        // So does the tab shown after a close.
        local.action(Action::RemoveTab(active.unwrap())).unwrap();
        assert_eq!(local.tab.screen.tab, Some(tab(&local, "a")));

        new_group(&mut local, "a", "Docs");
        pin(&mut local, "a");
        assert_eq!(
            local.tab.screen.message,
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
            local.action(Action::Placement(request)).unwrap();
            local.tab.screen.message.clone()
        };
        let refused = "This tab cannot be pinned or grouped.";
        assert_eq!(toggle(&mut local, private), refused, "row not committed");
        let named = tab(&local, "a");
        let entry = local.tabs.iter_mut().find(|tab| tab.id == private);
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
        let entry = local.tabs.iter().find(|tab| tab.id == named).unwrap();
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
        let docs = new_group(&mut local, "ab", " Docs ");
        assert_eq!(local.tab.screen.message, "Created Docs with 2 tabs");
        let summary = group(&mut local, "Docs");
        assert_eq!(summary.tabs, 2);
        assert!(summary.color < COLORS);
        let send = |local: &mut Coordinator, request, message: &str, tabs: &str| {
            local.action(Action::Placement(request)).unwrap();
            assert_eq!(local.tab.screen.message, message);
            assert_eq!(shown(local), tabs);
        };
        let placed = |local: &mut Coordinator, labels, to, message: &str, tabs: &str| {
            place(local, labels, to);
            assert_eq!(local.tab.screen.message, message);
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
            },
            "Renamed Docs to Text",
            "*d *e Text:a Text:b c",
        );
        let section = Section::Pinned;
        let request = PlacementRequest::Dissolve { session, section };
        let tabs = "Text:a Text:b d e c";
        send(&mut local, request, "Unpinned 2 tabs", tabs);
        let section = Section::Group(docs);
        let request = PlacementRequest::Dissolve { session, section };
        send(&mut local, request.clone(), "Ungrouped Text", "a b d e c");
        assert!(local.tab.screen.groups.is_empty());
        let gone = "That group no longer exists.";
        send(&mut local, request, gone, "a b d e c");
        // A request about a session the window has left changes nothing.
        let request = PlacementRequest::Dissolve {
            session: Id::fresh().unwrap(),
            section: Section::Pinned,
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
        settle(&mut local, loaded);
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
        settle(&mut local, loaded);
        let comparison = local.tab.screen.tab.unwrap();
        assert_ne!(comparison, edited);
        local.switch_tab(edited).unwrap();
        // Shown between its neighbours, as after a reorder.
        let from = local.tabs.iter().position(|tab| tab.id == comparison);
        let entry = local.tabs.remove(from.unwrap());
        let after = local.tabs.iter().position(|tab| tab.id == edited).unwrap();
        local.tabs.insert(after + 1, entry);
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
            let entry = local.tabs.iter().find(|tab| tab.id == id).unwrap();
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
        };
        peer.action(Action::Placement(request)).unwrap();
        follow(&mut peer, format!("*d Text:a Text:c b {version}"));
        for (section, expected) in [
            (Section::Group(docs), format!("*d a c b {version}")),
            (Section::Pinned, format!("d a c b {version}")),
        ] {
            let request = PlacementRequest::Dissolve { session, section };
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
        let groups = local.tab.screen.groups.clone();
        // Still inside the delay when the window quits.
        collapse(&mut local, two, true);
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
        open(&mut local, &root, "ab");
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
        collapse(&mut peer, two, true);
        elapse(&mut peer);
        assert_eq!(saved_flags(&peer).0, [false, true]);
        let generation = saved_flags(&peer).1;
        elapse(&mut peer);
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
        collapse(&mut local, one, true);
        local.save_collapsed(session);
        release.send(()).unwrap();
        assert!(first.recv().unwrap().unwrap());
        for reply in queued {
            reply.recv().unwrap().unwrap();
        }
        assert_eq!(saved_flags(&local).0, [false]);
        elapse(&mut local);
        assert_eq!(saved_flags(&local).0, [true]);

        fail.0.store(true, Ordering::Release);
        collapse(&mut local, one, false);
        elapse(&mut local);
        assert!(
            local
                .tab
                .screen
                .message
                .starts_with("Collapsed groups were not saved: "),
            "{}",
            local.tab.screen.message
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
        assert_eq!(local.tab.screen.message, "Created Docs with b");
        assert_eq!(shown(&mut local), "Docs:b a");
        armed(&fail);
        let request = PlacementRequest::RenameGroup {
            session: local.session_scope().unwrap(),
            id: docs,
            expected_name: "Docs".into(),
            name: "Text".into(),
        };
        local.action(Action::Placement(request)).unwrap();
        assert_eq!(local.tab.screen.message, "Renamed Docs to Text");
        assert_eq!(shown(&mut local), "Text:b a");
        assert!(!fail.armed.load(Ordering::Acquire), "both were uncertain");
        assert_eq!(saved_flags(&local).1, generation + 2);
        assert_eq!(inbox.try_iter().count(), 0, "no alert");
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
}
