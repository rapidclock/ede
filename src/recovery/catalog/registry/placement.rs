//! Pin, unpin and group tabs, and rename, dissolve and collapse groups.
//!
//! Every window of a session shares these changes, so each is checked against
//! the locked catalog and refused as a whole when the requesting window's view
//! of the tabs is out of date. None changes a membership revision: where a tab
//! sits says nothing about its content or its session, and work another window
//! has admitted on the tab must not fail because of it.

use super::{
    Group, Placement, Records, Tab, TabAuthority, TabUpdate, Update, fresh_id,
    tabs::{order_after, require_session},
};
use crate::recovery::{
    Id,
    catalog::groups::{
        self, COLORS, DisplayOrder, NameError, arriving_name, check_name, pick_color,
    },
};
use crate::text::grouped;
use std::{collections::HashMap, error, fmt, io};

/// Tabs of one session to place together, all or none.
pub(crate) struct PlaceBatch {
    pub(crate) session: Id,
    /// In any order: tabs keep their relative display order.
    pub(crate) tabs: Vec<PlaceTab>,
    pub(crate) to: PlaceTo,
}

/// A tab as the requesting window knows it.
pub(crate) struct PlaceTab {
    pub(crate) at: TabAuthority,
    /// Where the window believes the tab is.
    pub(crate) from: Placement,
    /// What the window calls the tab, for a refusal that names it.
    pub(crate) name: String,
}

/// Where a [`PlaceBatch`] puts its tabs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PlaceTo {
    /// The end of the pinned section.
    Pinned,
    /// The end of an existing group. Tabs already in it stay where they are.
    Group(Id),
    /// A group created for them. The proposed color is used when no other
    /// group of the session has it.
    NewGroup { name: String, color: u8 },
    /// Before the other ungrouped tabs.
    Ungrouped,
}

/// A section that can be dissolved into the ungrouped tabs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Section {
    Pinned,
    Group(Id),
}

/// Why a placement or group change was refused. The catalog is unchanged and
/// the text is what the user reads.
///
/// It is carried inside an [`io::Error`], so a window can tell a refusal from
/// a storage failure without matching on the text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PlacementError {
    /// A tab was closed, moved, or placed elsewhere since the window saw it.
    Changed,
    /// The group to put tabs in is gone.
    TargetGone,
    /// The group to change is gone.
    GroupGone,
    /// The group to move does not have exactly the tabs the window saw in it.
    GroupChanged,
    /// The group no longer has the name the user started from.
    Renamed,
    /// Pinned tabs, by name when there is one, cannot join a group.
    Pinned(Tabs),
    /// Grouped tabs cannot be pinned.
    Grouped(Tabs),
    /// The tab has no catalog row, so no other window could see it placed.
    Private,
    Name(NameError),
}

/// The tabs a refusal is about.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Tabs {
    One(String),
    Many(usize),
}

impl PlacementError {
    /// The refusal in `error`, or `None` when it is a failure.
    pub(crate) fn of(error: &io::Error) -> Option<&Self> {
        error.get_ref()?.downcast_ref()
    }
}

impl fmt::Display for PlacementError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Changed => f.write_str("Tabs changed in another window. Try again."),
            Self::TargetGone => f.write_str("That group no longer exists. Choose again."),
            Self::GroupGone => f.write_str("That group no longer exists."),
            Self::GroupChanged => f.write_str("Group changed in another window. Try again."),
            Self::Renamed => f.write_str("Group was renamed in another window."),
            Self::Pinned(Tabs::One(name)) => {
                write!(f, "Unpin {name} before adding it to a group.")
            }
            Self::Pinned(Tabs::Many(count)) => {
                write!(
                    f,
                    "Unpin {} tabs before adding them to a group.",
                    grouped(*count as u64)
                )
            }
            Self::Grouped(Tabs::One(name)) => {
                write!(f, "Remove {name} from its group before pinning it.")
            }
            Self::Grouped(Tabs::Many(count)) => write!(
                f,
                "Remove {} tabs from their groups before pinning them.",
                grouped(*count as u64)
            ),
            Self::Private => f.write_str("This tab cannot be pinned or grouped."),
            Self::Name(error) => error.fmt(f),
        }
    }
}

impl error::Error for PlacementError {}

impl From<PlacementError> for io::Error {
    fn from(error: PlacementError) -> Self {
        Self::other(error)
    }
}

/// Move the tabs of a batch, creating or emptying groups as needed.
pub(super) fn prepare_place(
    records: &Records,
    generation: u64,
    batch: PlaceBatch,
) -> io::Result<Update> {
    let rows = Rows::read(records, batch.session)?;
    let mut requested = HashMap::with_capacity(batch.tabs.len());
    for tab in &batch.tabs {
        if requested.insert(tab.at.id, tab).is_some() {
            return Err(PlacementError::Changed.into());
        }
    }
    // In display order, which the tabs keep among themselves.
    let chosen: Vec<&Tab> = rows
        .tabs
        .iter()
        .filter(|row| {
            requested
                .get(&row.id)
                .is_some_and(|tab| tab.at == TabAuthority::from(*row) && tab.from == row.placement)
        })
        .collect();
    if chosen.is_empty() || chosen.len() != batch.tabs.len() {
        return Err(PlacementError::Changed.into());
    }
    if let PlaceTo::Group(id) = batch.to
        && !rows.groups.iter().any(|group| group.id == id)
    {
        return Err(PlacementError::TargetGone.into());
    }
    // The tabs in the way of the change, as its refusal names them.
    let blocking = |blocks: fn(Placement) -> bool| {
        let mut blocking = chosen.iter().filter(|row| blocks(row.placement));
        let first = blocking.next()?;
        Some(match blocking.count() {
            0 => Tabs::One(requested[&first.id].name.clone()),
            others => Tabs::Many(others + 1),
        })
    };
    let refusal = match batch.to {
        PlaceTo::Pinned => blocking(|from| matches!(from, Placement::Group(_)))
            .map(PlacementError::Grouped)
            .or_else(|| {
                blocking(|from| from == Placement::Pinned).map(|_| PlacementError::Changed)
            }),
        PlaceTo::Group(_) | PlaceTo::NewGroup { .. } => {
            blocking(|from| from == Placement::Pinned).map(PlacementError::Pinned)
        }
        PlaceTo::Ungrouped => {
            blocking(|from| from == Placement::Ungrouped).map(|_| PlacementError::Changed)
        }
    };
    if let Some(refusal) = refusal {
        return Err(refusal.into());
    }
    let mut created_group = None;
    let to = match batch.to {
        PlaceTo::Pinned => Placement::Pinned,
        PlaceTo::Group(id) => Placement::Group(id),
        PlaceTo::NewGroup { name, color } => {
            let name = check_name(&name, rows.groups.iter().map(|group| group.name.as_str()))
                .map_err(PlacementError::Name)?;
            let used = rows.groups.iter().map(|group| group.color);
            let color = if color < COLORS && !used.clone().any(|used| used == color) {
                color
            } else {
                pick_color(used, groups::random()?)
            };
            let id = fresh_id(records)?;
            created_group = Some(Group {
                id,
                session: batch.session,
                created: generation,
                name,
                color,
                collapsed: false,
            });
            Placement::Group(id)
        }
        PlaceTo::Ungrouped => Placement::Ungrouped,
    };
    Ok(Update {
        tabs: rows.place(&chosen, to)?,
        created_group,
        ..Update::default()
    })
}

/// Ungroup every tab a section has now, including those the requesting window
/// has not seen yet.
pub(super) fn prepare_dissolve(
    records: &Records,
    session: Id,
    section: Section,
) -> io::Result<Update> {
    let rows = Rows::read(records, session)?;
    let from = match section {
        Section::Pinned => Placement::Pinned,
        Section::Group(id) => {
            rows.group(id)?;
            Placement::Group(id)
        }
    };
    let chosen: Vec<&Tab> = rows
        .tabs
        .iter()
        .filter(|tab| tab.placement == from)
        .collect();
    Ok(Update {
        tabs: rows.place(&chosen, Placement::Ungrouped)?,
        ..Update::default()
    })
}

pub(super) fn prepare_rename(
    records: &Records,
    session: Id,
    id: Id,
    expected_name: &str,
    name: &str,
) -> io::Result<Update> {
    let rows = Rows::read(records, session)?;
    let group = rows.group(id)?;
    if group.name != expected_name {
        return Err(PlacementError::Renamed.into());
    }
    let others = rows.groups.iter().filter(|other| other.id != id);
    let name =
        check_name(name, others.map(|group| group.name.as_str())).map_err(PlacementError::Name)?;
    Ok(Update {
        groups: vec![Group {
            name,
            ..group.clone()
        }],
        ..Update::default()
    })
}

pub(super) fn prepare_group_view(
    records: &Records,
    session: Id,
    collapsed: &[(Id, bool)],
) -> io::Result<Update> {
    let mut groups = Rows::read(records, session)?.groups;
    for group in &mut groups {
        if let Some((_, collapsed)) = collapsed.iter().find(|(id, _)| *id == group.id) {
            group.collapsed = *collapsed;
        }
    }
    Ok(Update {
        groups,
        ..Update::default()
    })
}

/// The group `id` as it is now, and as it arrives in another session together
/// with the `named` tabs, which must be exactly its tabs in their order.
///
/// It keeps its ID. In the destination it counts as created by this
/// publication, so it comes after the groups that are there and starts out
/// expanded. Its name and color change only if one of those groups has them.
pub(super) fn prepare_group_move(
    records: &Records,
    generation: u64,
    (source, destination): (Id, Id),
    id: Id,
    named: impl Iterator<Item = TabAuthority>,
) -> io::Result<(Group, Group)> {
    let rows = Rows::read(records, source)?;
    let group = rows.group(id)?.clone();
    let tabs = rows.tabs.iter();
    let tabs = tabs.filter(|tab| tab.placement == Placement::Group(id));
    if !tabs.map(TabAuthority::from).eq(named) {
        return Err(PlacementError::GroupChanged.into());
    }
    let others = session_groups(records, destination);
    let names: Vec<_> = others.iter().map(|other| other.name.as_str()).collect();
    let used = others.iter().map(|other| other.color);
    let color = if used.clone().any(|used| used == group.color) {
        pick_color(used, groups::random()?)
    } else {
        group.color
    };
    let arriving = Group {
        id,
        session: destination,
        created: generation,
        name: arriving_name(&group.name, &names),
        color,
        collapsed: false,
    };
    Ok((group, arriving))
}

/// The groups of a session, in no particular order.
pub(super) fn session_groups(records: &Records, session: Id) -> Vec<Group> {
    let groups = records.groups().filter(|group| group.session == session);
    groups.cloned().collect()
}

/// A session's groups and ordinary tabs in the locked catalog.
struct Rows {
    groups: Vec<Group>,
    /// In display order. Retained scratches are left out, so nothing here can
    /// place or renumber one.
    tabs: Vec<Tab>,
    /// The highest order of any row, retained scratches included.
    last: Option<u64>,
}

impl Rows {
    fn read(records: &Records, session: Id) -> io::Result<Self> {
        require_session(records, session)?;
        let groups = session_groups(records, session);
        let rows = records.tabs().filter(|tab| tab.session == session);
        let last = rows.clone().map(|tab| tab.order).max();
        let mut tabs: Vec<_> = rows
            .filter(|tab| !tab.kind.is_retained())
            .cloned()
            .collect();
        let display = DisplayOrder::new(&groups);
        tabs.sort_unstable_by_key(|tab| display.key(tab.placement, tab.order));
        Ok(Self { groups, tabs, last })
    }

    fn group(&self, id: Id) -> io::Result<&Group> {
        self.groups
            .iter()
            .find(|group| group.id == id)
            .ok_or_else(|| PlacementError::GroupGone.into())
    }

    /// Put `chosen` in `to`: at the end of the pinned section or of a group,
    /// or before the other ungrouped tabs.
    ///
    /// Every changed row gets an order above all present ones, so no two rows
    /// share one however the change is interleaved with retained scratches.
    fn place(&self, chosen: &[&Tab], to: Placement) -> io::Result<Vec<TabUpdate>> {
        let arriving: Vec<&Tab> = chosen
            .iter()
            .copied()
            .filter(|tab| tab.placement != to)
            .collect();
        // Tabs can only be added after the ungrouped ones, so those that must
        // follow the arrivals are renumbered after them.
        let following = self.tabs.iter().filter(|tab| {
            to == Placement::Ungrouped
                && !arriving.is_empty()
                && tab.placement == Placement::Ungrouped
        });
        let mut last = self.last;
        arriving
            .iter()
            .copied()
            .chain(following)
            .map(|tab| {
                let order = last.map_or(Ok(0), order_after)?;
                last = Some(order);
                Ok(TabUpdate {
                    replaces: Some(tab.id),
                    replacement: Some(Tab {
                        order,
                        placement: to,
                        ..tab.clone()
                    }),
                })
            })
            .collect()
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::recovery::{
        Options,
        catalog::{
            Reader, Record, StreamSource, TabKind,
            registry::{
                Change, ChangeStatus, NewTab, Registry, TabChange, Work,
                closing::tests::{FailSync, batch, create, named, options, retain, scratch},
            },
        },
        profile::{reap_streams, transact, transact_request, transact_tab},
    };
    use std::{fs, path::Path};

    /// A session "Work" with named tabs, each called by one letter.
    pub(in super::super) struct Fixture {
        _directory: tempfile::TempDir,
        pub(in super::super) options: Options,
        pub(in super::super) registry: Registry,
        pub(in super::super) session: Id,
    }

    impl Fixture {
        pub(in super::super) fn new(names: &str) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let options = options(directory.path());
            let mut registry = Registry::open(options.clone()).unwrap();
            let session = create(&mut registry, "Work").id;
            for name in names.chars() {
                named(&mut registry, session, Path::new(&format!("/{name}")));
            }
            Self {
                _directory: directory,
                options,
                registry,
                session,
            }
        }

        pub(in super::super) fn bytes(&self) -> Vec<u8> {
            fs::read(self.options.root.join("catalog")).unwrap()
        }

        /// Every tab row of the session, retained scratches included.
        pub(in super::super) fn rows(&self) -> Vec<Tab> {
            Reader::open(&self.options.root.join("catalog"))
                .unwrap()
                .filter_map(|row| match row.unwrap() {
                    Record::Tab(tab) if tab.session == self.session => Some(tab),
                    _ => None,
                })
                .collect()
        }

        pub(in super::super) fn row(&self, name: &str) -> Tab {
            self.rows()
                .into_iter()
                .find(|row| label(row) == name)
                .unwrap()
        }

        pub(in super::super) fn groups(&self) -> Vec<Group> {
            let view = self.registry.snapshot(Some(self.session), None).unwrap();
            view.unwrap().groups
        }

        pub(in super::super) fn group(&self, name: &str) -> Group {
            let mut groups = self.groups().into_iter();
            groups.find(|group| group.name == name).unwrap()
        }

        /// The session as a window would show it: `*a` is pinned, `Docs:b` is
        /// in a group and `c` is neither.
        pub(in super::super) fn shown(&self) -> String {
            let view = self.registry.snapshot(Some(self.session), None).unwrap();
            let view = view.unwrap();
            let tabs = view.tabs.iter().map(|tab| match tab.placement {
                Placement::Ungrouped => label(tab),
                Placement::Pinned => format!("*{}", label(tab)),
                Placement::Group(id) => {
                    let group = view.groups.iter().find(|group| group.id == id);
                    format!("{}:{}", group.unwrap().name, label(tab))
                }
            });
            tabs.collect::<Vec<_>>().join(" ")
        }

        /// The tabs with these one-letter names as a window that is up to
        /// date knows them.
        pub(in super::super) fn tabs(&self, names: &str) -> Vec<PlaceTab> {
            let known = |name: char| {
                let row = self.row(&name.to_string());
                PlaceTab {
                    at: TabAuthority::from(&row),
                    from: row.placement,
                    name: label(&row),
                }
            };
            names.chars().map(known).collect()
        }

        pub(in super::super) fn change(&mut self, change: Change) -> io::Result<u64> {
            transact(&mut self.registry, change)
        }

        pub(in super::super) fn place(&mut self, names: &str, to: PlaceTo) -> io::Result<u64> {
            let batch = PlaceBatch {
                session: self.session,
                tabs: self.tabs(names),
                to,
            };
            self.change(Change::Place(batch))
        }

        /// Group tabs under a new name and return the group's ID.
        pub(in super::super) fn grouped(&mut self, names: &str, name: &str) -> Id {
            self.place(names, new_group(name)).unwrap();
            self.group(name).id
        }

        /// The change is refused with `message` and leaves no trace.
        #[track_caller]
        fn refused(&mut self, change: Change, message: &str) {
            let before = self.bytes();
            let error = self.change(change).unwrap_err();
            assert_eq!(error.to_string(), message);
            assert!(PlacementError::of(&error).is_some(), "{message}");
            assert_eq!(self.bytes(), before, "{message}");
        }
    }

    fn new_group(name: &str) -> PlaceTo {
        PlaceTo::NewGroup {
            name: name.into(),
            color: 0,
        }
    }

    fn label(tab: &Tab) -> String {
        match &tab.kind {
            TabKind::Named { path, .. } => path.file_name().unwrap().to_string_lossy().into(),
            TabKind::Scratch { .. } => "scratch".into(),
            TabKind::Stream { label, .. } => label.clone(),
        }
    }

    /// Stage 08: every tab of a session can have a group of its own, and a
    /// reader and a relaunch find them all.
    #[test]
    fn a_session_can_have_a_group_for_every_tab() {
        const TABS: usize = 150;
        let names: String = ('\u{4e00}'..).take(TABS).collect();
        let mut work = Fixture::new(&names);
        for (n, name) in names.chars().enumerate() {
            work.grouped(&name.to_string(), &format!("Group {n}"));
        }
        let tabs = names.chars().enumerate();
        let tabs = tabs.map(|(n, name)| format!("Group {n}:{name}"));
        let expected = tabs.collect::<Vec<_>>().join(" ");
        assert_eq!(work.shown(), expected);
        assert_eq!(work.groups().len(), TABS);
        work.registry = Registry::open(work.options.clone()).unwrap();
        assert_eq!(work.shown(), expected);
    }

    /// C3, C10: each target puts one or several non-adjacent tabs where the
    /// user expects them. Changed rows get fresh orders above every other
    /// row; the rest, a retained scratch among them, are not touched, and
    /// neither are membership revisions or the session record.
    #[test]
    fn placing_tabs_gives_the_specified_display_order() {
        let mut work = Fixture::new("abc");
        let retained = scratch(&mut work.registry, work.session, "kept").id;
        for name in ["/d", "/e", "/f"] {
            named(&mut work.registry, work.session, Path::new(name));
        }
        // The retained scratch also has the highest order, so an order taken
        // from the visible tabs alone would collide with it.
        let last = scratch(&mut work.registry, work.session, "last").id;
        retain(&work.options, retained, "missing");
        retain(&work.options, last, "missing");
        let session = |work: &Fixture| {
            let view = work.registry.snapshot(Some(work.session), None).unwrap();
            view.unwrap().session
        };
        let original = session(&work);

        type Step = (fn(&Fixture) -> Change, &'static str, usize);
        fn place(work: &Fixture, names: &str, to: PlaceTo) -> Change {
            Change::Place(PlaceBatch {
                session: work.session,
                tabs: work.tabs(names),
                to,
            })
        }
        let steps: &[Step] = &[
            // One tab, then two that are not adjacent, named out of order.
            (|w| place(w, "c", PlaceTo::Pinned), "*c a b d e f", 1),
            (|w| place(w, "ea", PlaceTo::Pinned), "*c *a *e b d f", 2),
            (|w| place(w, "f", new_group("One")), "*c *a *e One:f b d", 1),
            // The first ungrouped tab, ahead of those that were there.
            (
                |w| place(w, "a", PlaceTo::Ungrouped),
                "*c *e One:f a b d",
                3,
            ),
            (
                |w| place(w, "db", new_group("Two")),
                "*c *e One:f Two:b Two:d a",
                2,
            ),
            // `f` is in the group already and stays ahead of the others.
            (
                |w| place(w, "bfa", PlaceTo::Group(w.group("One").id)),
                "*c *e One:f One:b One:a Two:d",
                2,
            ),
            (
                |w| place(w, "f", PlaceTo::Group(w.group("One").id)),
                "*c *e One:f One:b One:a Two:d",
                0,
            ),
            // From two sections at once: they keep their display order.
            (
                |w| place(w, "bc", PlaceTo::Ungrouped),
                "*e One:f One:a Two:d c b",
                2,
            ),
            (
                |w| Change::Dissolve {
                    session: w.session,
                    section: Section::Group(w.group("One").id),
                },
                "*e Two:d f a c b",
                4,
            ),
            (
                |w| Change::Dissolve {
                    session: w.session,
                    section: Section::Pinned,
                },
                "Two:d e f a c b",
                5,
            ),
            // Nothing is pinned any more.
            (
                |w| Change::Dissolve {
                    session: w.session,
                    section: Section::Pinned,
                },
                "Two:d e f a c b",
                0,
            ),
        ];
        for (change, shown, changed) in steps {
            let before = work.rows();
            let highest = before.iter().map(|row| row.order).max().unwrap();
            let change = change(&work);
            work.change(change).unwrap();
            assert_eq!(work.shown(), *shown);
            let after = work.rows();
            assert_eq!(after.len(), before.len());
            let mut moved = 0;
            for old in before {
                let new = after.iter().find(|row| row.id == old.id).unwrap();
                if *new != old {
                    moved += 1;
                    assert!(new.order > highest, "{shown}: {new:?}");
                    // Only the place changed.
                    let restored = Tab {
                        order: old.order,
                        placement: old.placement,
                        ..new.clone()
                    };
                    assert_eq!(restored, old, "{shown}");
                    assert_ne!(new.id, retained);
                    assert_ne!(new.id, last);
                }
            }
            assert_eq!(moved, *changed, "{shown}");
            assert_eq!(session(&work), original, "{shown}");
        }
    }

    /// Orders are never reused or wrapped: at the end of the range a change is
    /// refused as a whole.
    #[test]
    fn placing_refuses_to_run_out_of_orders() {
        let mut work = Fixture::new("ab");
        let path = work.options.root.join("catalog");
        let rows: Vec<_> = Reader::open(&path)
            .unwrap()
            .map(|row| {
                let mut row = row?;
                if let Record::Tab(tab) = &mut row
                    && label(tab) == "b"
                {
                    tab.order = u64::MAX - 1;
                }
                Ok(row)
            })
            .collect();
        let generation = Reader::open(&path).unwrap().generation + 1;
        crate::recovery::catalog::publish(&work.options, generation, rows)
            .unwrap()
            .confirmed()
            .unwrap();
        work.registry.page(None).unwrap();
        let before = work.bytes();
        let error = work.place("ab", PlaceTo::Pinned).unwrap_err();
        assert_eq!(error.to_string(), "Tab ordering limit reached");
        assert_eq!(work.bytes(), before);
        work.place("a", PlaceTo::Pinned).unwrap();
        assert_eq!(work.shown(), "*a b");
    }

    /// C4: moving a group's last tab elsewhere deletes the group.
    #[test]
    fn placing_the_last_tab_elsewhere_deletes_its_group() {
        let mut work = Fixture::new("abcd");
        work.grouped("ab", "One");
        let two = work.grouped("c", "Two");
        work.place("a", PlaceTo::Group(two)).unwrap();
        assert_eq!(work.groups().len(), 2);
        work.place("b", PlaceTo::Group(two)).unwrap();
        assert_eq!(work.shown(), "Two:c Two:a Two:b d");
        assert_eq!(work.groups().len(), 1);
        // A new group that takes every tab replaces the old one.
        work.grouped("abc", "Three");
        assert_eq!(work.shown(), "Three:c Three:a Three:b d");
        assert_eq!(work.groups().len(), 1);
        work.place("abc", PlaceTo::Ungrouped).unwrap();
        assert_eq!(work.shown(), "c a b d");
        assert_eq!(work.groups(), []);
    }

    /// C4: dissolving a group deletes it and no other.
    #[test]
    fn dissolving_a_group_deletes_it() {
        let mut work = Fixture::new("abc");
        let one = work.grouped("a", "One");
        work.grouped("b", "Two");
        work.change(Change::Dissolve {
            session: work.session,
            section: Section::Group(one),
        })
        .unwrap();
        assert_eq!(work.shown(), "Two:b a c");
        assert_eq!(work.groups().len(), 1);
    }

    /// C4: closing a group's last tab deletes the group.
    #[test]
    fn removing_the_last_tab_deletes_its_group() {
        let mut work = Fixture::new("abc");
        work.grouped("ab", "One");
        for (name, groups) in [("a", 1), ("b", 0)] {
            let at = TabAuthority::from(&work.row(name));
            work.change(Change::Tab(TabChange::Remove {
                at,
                content: None,
                kept: Vec::new(),
            }))
            .unwrap();
            assert_eq!(work.groups().len(), groups);
        }
        assert_eq!(work.shown(), "c");
    }

    /// C4: a stream tab whose window has exited takes its group with it when
    /// it is reaped.
    #[test]
    fn reaping_a_dead_stream_deletes_its_group() {
        let mut work = Fixture::new("a");
        let mut peer = Registry::open(work.options.clone()).unwrap();
        let stream = TabChange::Add {
            session: work.session,
            id: Id::fresh().unwrap(),
            kind: NewTab::Stream(StreamSource::Stdin, "s".into()),
        };
        transact_tab(&mut peer, stream).unwrap();
        work.grouped("s", "One");
        reap_streams(&mut work.registry, work.session).unwrap();
        assert_eq!(work.shown(), "One:s a", "its owner is still running");
        drop(peer);
        reap_streams(&mut work.registry, work.session).unwrap();
        assert_eq!(work.shown(), "a");
        assert_eq!(work.groups(), []);
    }

    /// C4: a closed session's groups go with it, whether its scratches are
    /// discarded or moved.
    #[test]
    fn closing_a_session_deletes_its_groups() {
        for move_all in [false, true] {
            let mut work = Fixture::new("ab");
            scratch(&mut work.registry, work.session, "text");
            let kept = create(&mut work.registry, "Kept").id;
            let tab = named(&mut work.registry, kept, Path::new("/k"));
            let place = PlaceBatch {
                session: kept,
                tabs: vec![PlaceTab {
                    at: TabAuthority::from(&tab),
                    from: Placement::Ungrouped,
                    name: "k".into(),
                }],
                to: new_group("Stays"),
            };
            work.change(Change::Place(place)).unwrap();
            work.grouped("a", "One");
            let id = TabAuthority::from(&work.row("scratch"));
            let place = PlaceBatch {
                session: work.session,
                tabs: vec![PlaceTab {
                    at: id,
                    from: Placement::Ungrouped,
                    name: "scratch".into(),
                }],
                to: new_group("Two"),
            };
            work.change(Change::Place(place)).unwrap();
            let survey = work.registry.close_survey(work.session).unwrap();
            let kept = require_session(&work.registry.saved(), kept).unwrap();
            work.change(batch(&survey, move_all.then_some(&kept)))
                .unwrap();
            work.session = kept.id;
            let shown = if move_all {
                "Stays:k scratch"
            } else {
                "Stays:k"
            };
            assert_eq!(work.shown(), shown);
            let groups = Reader::open(&work.options.root.join("catalog"))
                .unwrap()
                .filter(|row| matches!(row, Ok(Record::Group(_))))
                .count();
            assert_eq!(groups, 1);
        }
    }

    /// C5: renaming checks the name against the session's other groups and
    /// the name the user started from.
    #[test]
    fn renaming_a_group_checks_the_new_and_the_expected_name() {
        let mut work = Fixture::new("abc");
        let docs = work.grouped("a", "Docs");
        work.grouped("b", "Tests");
        let session = work.session;
        let rename = |id, expected: &str, name: &str| Change::RenameGroup {
            session,
            id,
            expected_name: expected.into(),
            name: name.into(),
        };
        for (name, message) in [
            ("  ", "Name the group."),
            ("tests", "A group named Tests already exists."),
            ("pinned", "Pinned is reserved."),
            ("a\u{1b}b", "Use printable characters."),
            ("abcdefghijklmnopqrstuvwxy", "Use at most 24 cells."),
        ] {
            work.refused(rename(docs, "Docs", name), message);
        }
        // The same name changes nothing; a new spelling of it is allowed.
        let before = work.groups();
        work.change(rename(docs, "Docs", " Docs ")).unwrap();
        assert_eq!(work.groups(), before);
        work.change(rename(docs, "Docs", "DOCS")).unwrap();
        assert_eq!(work.shown(), "DOCS:a Tests:b c");
        work.refused(
            rename(docs, "Docs", "Other"),
            "Group was renamed in another window.",
        );
        work.refused(
            rename(Id::fresh().unwrap(), "Docs", "Other"),
            "That group no longer exists.",
        );
        // A new group follows the same rules, and another session may use the
        // same names.
        let create_group = |work: &Fixture, name: &str| {
            Change::Place(PlaceBatch {
                session: work.session,
                tabs: work.tabs("c"),
                to: new_group(name),
            })
        };
        let change = create_group(&work, "docs");
        work.refused(change, "A group named DOCS already exists.");
        let other = create(&mut work.registry, "Other").id;
        named(&mut work.registry, other, Path::new("/c"));
        work.session = other;
        let change = create_group(&work, " docs ");
        work.change(change).unwrap();
        assert_eq!(work.shown(), "docs:c");
    }

    /// C6: a proposed color is used only while no group of the session has
    /// it; otherwise the new group gets a free one.
    #[test]
    fn a_proposed_color_is_honored_only_when_free() {
        let mut work = Fixture::new("abcdefgh");
        let mut colors = Vec::new();
        for (name, color, honored) in [
            ("a", 3, true),
            ("b", 3, false),
            // Not a color at all.
            ("c", COLORS, false),
        ] {
            let to = PlaceTo::NewGroup {
                name: name.into(),
                color,
            };
            work.place(name, to).unwrap();
            let group = work.group(name);
            assert!(!group.collapsed);
            assert_eq!(group.color == color, honored);
            assert!(group.color < COLORS);
            assert!(!colors.contains(&group.color), "{colors:?}");
            colors.push(group.color);
        }
        for name in "defgh".chars() {
            work.grouped(&name.to_string(), &name.to_string());
        }
        let mut colors: Vec<_> = work.groups().iter().map(|group| group.color).collect();
        colors.sort_unstable();
        assert_eq!(colors, Vec::from_iter(0..COLORS));
    }

    /// C7: every refusal says why and leaves the catalog as it was.
    #[test]
    fn refusals_name_their_reason_and_change_nothing() {
        let mut work = Fixture::new("abcdef");
        work.place("ab", PlaceTo::Pinned).unwrap();
        let one = work.grouped("cd", "One");
        let session = work.session;
        let place = |tabs, to| Change::Place(PlaceBatch { session, tabs, to });
        let changed = "Tabs changed in another window. Try again.";

        // The tab was closed, moved or replaced since the window saw it.
        for other in 0..3 {
            let mut tabs = work.tabs("ef");
            match other {
                0 => tabs[1].at.membership += 1,
                1 => tabs[1].at.id = Id::fresh().unwrap(),
                _ => tabs[1].at.session = Id::fresh().unwrap(),
            }
            work.refused(place(tabs, PlaceTo::Pinned), changed);
        }
        // Another window placed it since. This also refuses tabs that are
        // already where they should go.
        for (name, from, to) in [
            ("a", Placement::Ungrouped, PlaceTo::Pinned),
            ("a", Placement::Pinned, PlaceTo::Pinned),
            ("a", Placement::Group(one), PlaceTo::Ungrouped),
            ("c", Placement::Ungrouped, PlaceTo::Group(one)),
            ("e", Placement::Pinned, PlaceTo::Ungrouped),
            ("e", Placement::Ungrouped, PlaceTo::Ungrouped),
        ] {
            let mut tabs = work.tabs(name);
            tabs[0].from = from;
            work.refused(place(tabs, to), changed);
        }
        work.refused(place(Vec::new(), PlaceTo::Pinned), changed);
        let twice = work.tabs("ee");
        work.refused(place(twice, PlaceTo::Pinned), changed);

        let gone = Id::fresh().unwrap();
        for (tabs, to, message) in [
            (
                "e",
                PlaceTo::Group(gone),
                "That group no longer exists. Choose again.",
            ),
            (
                "ea",
                PlaceTo::Group(one),
                "Unpin a before adding it to a group.",
            ),
            (
                "bea",
                new_group("New"),
                "Unpin 2 tabs before adding them to a group.",
            ),
            (
                "ec",
                PlaceTo::Pinned,
                "Remove c from its group before pinning it.",
            ),
            (
                "dec",
                PlaceTo::Pinned,
                "Remove 2 tabs from their groups before pinning them.",
            ),
            ("e", new_group("ONE"), "A group named One already exists."),
            ("e", new_group("Pinned"), "Pinned is reserved."),
        ] {
            let tabs = work.tabs(tabs);
            work.refused(place(tabs, to), message);
        }
        work.refused(
            Change::Dissolve {
                session,
                section: Section::Group(gone),
            },
            "That group no longer exists.",
        );
        // A group of another session is not a target here.
        let other = create(&mut work.registry, "Other").id;
        named(&mut work.registry, other, Path::new("/x"));
        work.session = other;
        let tabs = work.tabs("x");
        let change = Change::Place(PlaceBatch {
            session: other,
            tabs,
            to: PlaceTo::Group(one),
        });
        work.refused(change, "That group no longer exists. Choose again.");
        // A closed session is a failure of its own.
        let error = work
            .change(Change::Dissolve {
                session: gone,
                section: Section::Pinned,
            })
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(PlacementError::of(&error).is_none());
    }

    /// C7: dissolving a section includes a tab a peer added that this window
    /// has not seen.
    #[test]
    fn dissolving_includes_tabs_the_window_has_not_seen() {
        let mut work = Fixture::new("abc");
        let one = work.grouped("a", "One");
        let mut peer = Registry::open(work.options.clone()).unwrap();
        let batch = |to| PlaceBatch {
            session: work.session,
            tabs: work.tabs("c"),
            to,
        };
        transact(&mut peer, Change::Place(batch(PlaceTo::Group(one)))).unwrap();
        work.change(Change::Dissolve {
            session: work.session,
            section: Section::Group(one),
        })
        .unwrap();
        assert_eq!(work.shown(), "a c b");
    }

    /// C10: a Remove that a peer prepared before the tab was pinned still
    /// succeeds, and so does work it has claimed on the tab.
    #[test]
    fn work_admitted_before_a_pin_still_succeeds() {
        let mut work = Fixture::new("ab");
        let mut peer = Registry::open(work.options.clone()).unwrap();
        let at = TabAuthority::from(&work.row("b"));
        peer.claim(at, None, Work::Dirty).unwrap();
        work.place("b", PlaceTo::Pinned).unwrap();
        assert_eq!(TabAuthority::from(&work.row("b")), at);
        peer.release(at, Work::Dirty).unwrap();
        transact(
            &mut peer,
            Change::Tab(TabChange::Remove {
                at,
                content: None,
                kept: Vec::new(),
            }),
        )
        .unwrap();
        assert_eq!(work.shown(), "a");
    }

    /// C11: the saved collapsed flags are the last ones written, and a group
    /// deleted meanwhile is skipped.
    #[test]
    fn saving_the_collapsed_groups_skips_deleted_ones() {
        let mut work = Fixture::new("abc");
        let one = work.grouped("a", "One");
        let two = work.grouped("b", "Two");
        let session = work.session;
        let gone = Id::fresh().unwrap();
        let view = |collapsed| Change::GroupView { session, collapsed };
        let flags = |work: &Fixture| {
            let groups = work.groups();
            groups
                .iter()
                .map(|group| group.collapsed)
                .collect::<Vec<_>>()
        };
        work.change(view(vec![(gone, true), (two, true)])).unwrap();
        assert_eq!(flags(&work), [false, true]);
        work.change(view(vec![(one, true), (two, false)])).unwrap();
        assert_eq!(flags(&work), [true, false]);
        assert_eq!(work.shown(), "One:a Two:b c");
        work.session = gone;
        let error = work
            .change(Change::GroupView {
                session: gone,
                collapsed: Vec::new(),
            })
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    /// C13: a change whose publication was not confirmed is found by its
    /// receipt and not made twice, and its answer is still the group it
    /// created.
    #[test]
    fn an_uncertain_change_is_resolved_by_its_receipt() {
        let directory = tempfile::tempdir().unwrap();
        drop(Registry::open(options(directory.path())).unwrap());
        // The disk refuses every later change, so none is confirmed when it is
        // made.
        let options = Options {
            faults: Some(std::sync::Arc::new(FailSync::default())),
            ..options(directory.path())
        };
        let mut registry = Registry::open(options).unwrap();
        let session = create(&mut registry, "Work").id;
        let tab = named(&mut registry, session, Path::new("/a"));
        let uncertain = |registry: &mut Registry, change: Change| {
            let request = Id::fresh().unwrap();
            let status = registry.change(request, change).unwrap();
            assert!(matches!(status, ChangeStatus::Uncertain { .. }));
            let empty = Change::GroupView {
                session,
                collapsed: Vec::new(),
            };
            // The retry carries the request, so what it asks for is not run.
            let generation = transact_request(registry, request, empty).unwrap();
            let view = registry.snapshot(Some(session), None).unwrap().unwrap();
            assert_eq!(view.generation, generation, "published once");
            (request, view)
        };
        let place = PlaceBatch {
            session,
            tabs: vec![PlaceTab {
                at: TabAuthority::from(&tab),
                from: Placement::Ungrouped,
                name: "a".into(),
            }],
            to: new_group("One"),
        };
        let (request, view) = uncertain(&mut registry, Change::Place(place));
        let id = registry.published_group(request).unwrap();
        assert_eq!(view.groups.len(), 1);
        assert_eq!(view.groups[0].id, id);
        assert_eq!(view.tabs[0].placement, Placement::Group(id));
        assert!(registry.published_group(Id::fresh().unwrap()).is_err());

        let rename = Change::RenameGroup {
            session,
            id,
            expected_name: "One".into(),
            name: "Two".into(),
        };
        let (request, view) = uncertain(&mut registry, rename);
        assert_eq!(view.groups[0].name, "Two");
        assert!(registry.published_group(request).is_err());
    }
}
