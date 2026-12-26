//! Admit and publish a bounded batch against one locked catalog generation.

use super::{
    NewTab, Placement, Records, Registry, ScratchCheckpoint, TabAuthority, TabUpdate, Update,
    invalid, placement, tabs,
};
use crate::{
    recovery::{
        Id, View,
        catalog::{TabKind, groups::DisplayOrder},
    },
    ssh::address::Server,
};
use std::{collections::HashSet, io, path::Path};

/// The two membership revisions shown when the user chose a destination.
pub(crate) struct MoveBatch {
    pub(crate) source: (Id, u64),
    pub(crate) destination: (Id, u64),
    pub(crate) items: Vec<MoveItem>,
    /// The group that moves with its tabs, which `items` must name completely.
    /// Without one, no item may be pinned or grouped.
    pub(crate) group: Option<Id>,
}

/// Source authority and an optional newly prepared immutable scratch.
pub(crate) struct MoveItem {
    pub(crate) at: TabAuthority,
    pub(crate) base: Option<u64>,
    pub(crate) checkpoint: Option<(ScratchCheckpoint, View)>,
}

/// What became of a group that a [`MoveBatch`] moved, for the report.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MovedGroup {
    /// The group's name in the source session.
    pub(crate) name: String,
    /// Its name in the destination, which differs when that one was taken.
    pub(crate) arrived: String,
    /// The label of the destination.
    pub(crate) session: String,
}

/// Why `placed` pinned or grouped tabs cannot move to another session. The
/// terminal gives the same reason before it asks for a destination.
pub(crate) fn blocked_move(placed: usize) -> String {
    let tabs = if placed == 1 { "tab" } else { "tabs" };
    format!("Unpin or ungroup {placed} {tabs} to move")
}

/// Why the tab of the file `path` cannot move from a session on one of these
/// computers to a session on the other, if it cannot.
pub(crate) fn wrong_computer(
    path: &Path,
    from: Option<&Server>,
    to: Option<&Server>,
) -> Option<String> {
    let name = path.file_name().unwrap_or(path.as_os_str());
    let name = name.to_string_lossy();
    match (from, to) {
        (None, None) => None,
        (Some(from), Some(to)) if from.is_same(to) => None,
        (Some(from), _) => Some(format!(
            "{name} is on {from} and can only move to a Session on {from}"
        )),
        (None, Some(to)) => Some(format!(
            "{name} is on this computer and cannot move to a Session on {to}"
        )),
    }
}

impl Registry {
    /// No object becomes reachable until all rows and both session records pass admission.
    pub(super) fn prepare_move(
        &self,
        rows: &Records,
        generation: u64,
        batch: MoveBatch,
    ) -> io::Result<Update> {
        let mut source = tabs::require_session(rows, batch.source.0)?;
        let mut destination = tabs::require_session(rows, batch.destination.0)?;
        // Before the revisions: closing one of its tabs changes those too, and
        // what the user has to know is that the group is another one now.
        let group = batch
            .group
            .map(|id| {
                let sessions = (source.id, destination.id);
                let named = batch.items.iter().map(|item| item.at);
                placement::prepare_group_move(rows, generation, sessions, id, named)
            })
            .transpose()?;
        let from = batch.group.map_or(Placement::Ungrouped, Placement::Group);
        if source.id == destination.id || batch.items.is_empty() {
            return Err(invalid("Choose tabs and another session"));
        }
        if source.membership != batch.source.1 || destination.membership != batch.destination.1 {
            return Err(io::Error::other("Session tabs changed. Retry Move."));
        }
        let mut paths = HashSet::new();
        // The tabs either session could show first, with their placement.
        let mut staying = Vec::new();
        let mut present = Vec::new();
        let groups: Vec<_> = rows.groups().cloned().collect();
        let mut placed = 0;
        let mut order = 0;
        let named: HashSet<_> = batch.items.iter().map(|item| item.at.id).collect();
        let moved = |id| named.contains(&id);
        for tab in rows.tabs() {
            let ordinary = !tab.kind.is_retained();
            if tab.session == destination.id {
                order = order.max(tabs::order_after(tab.order)?);
                if ordinary {
                    present.push((tab.id, tab.placement, tab.order));
                }
                if let TabKind::Named { path, .. } = &tab.kind {
                    paths.insert(path.as_os_str());
                }
            } else if tab.session == source.id && ordinary {
                if !moved(tab.id) {
                    staying.push((tab.id, tab.placement, tab.order));
                } else if tab.placement != from {
                    placed += 1;
                }
            }
        }
        if placed > 0 {
            return Err(io::Error::other(blocked_move(placed)));
        }
        let display = DisplayOrder::new(&groups);
        let first = |tabs: &[(Id, Placement, u64)]| {
            tabs.iter()
                .min_by_key(|(_, placement, order)| display.key(*placement, *order))
                .map(|(id, ..)| *id)
        };
        source.focus = source
            .focus
            .filter(|id| !moved(*id))
            .or_else(|| first(&staying));
        destination.focus = destination
            .focus
            .or_else(|| first(&present))
            .or(Some(batch.items[0].at.id));
        let peers = self.peers(rows)?;
        let mut previous = None;
        let mut accepted = Vec::with_capacity(batch.items.len());
        for item in batch.items {
            let tab = tabs::require_tab(rows, item.at)?;
            if tab.session != source.id || previous.is_some_and(|old| tab.order <= old) {
                return Err(invalid("Source order changed. Retry Move."));
            }
            previous = Some(tab.order);
            self.check_move_claims(&peers, item.at)?;
            match &tab.kind {
                TabKind::Named { path, .. } if item.base.is_none() && item.checkpoint.is_none() => {
                    let to = destination.server.as_ref();
                    if let Some(reason) = wrong_computer(path, source.server.as_ref(), to) {
                        return Err(io::Error::other(reason));
                    }
                    peers.check_path(to, path)?;
                    if !paths.insert(path.as_os_str()) {
                        return Err(io::Error::other("Path already open in destination"));
                    }
                }
                TabKind::Scratch {
                    content,
                    recovery: false,
                    ..
                } if Some(*content) == item.base => {}
                TabKind::Scratch { .. } => {
                    return Err(io::Error::other("Scratch changed. Retry Move."));
                }
                // An address over HTTP(S) can be in any session.
                TabKind::Stream {
                    owner,
                    remote: Some(_),
                    ..
                } if *owner == self.instance => {}
                _ => return Err(invalid("Cannot move a live stream")),
            }
            accepted.push((tab.clone(), item.checkpoint));
        }
        let mut tabs = Vec::with_capacity(accepted.len());
        for (index, (mut tab, checkpoint)) in accepted.into_iter().enumerate() {
            if let Some((object, view)) = checkpoint {
                (tab.kind, tab.view) =
                    self.install_kind(NewTab::Scratch(object, view), generation)?;
            }
            tab.session = destination.id;
            tab.membership = generation;
            tab.order = order
                .checked_add(index as u64)
                .ok_or_else(|| invalid("Tab ordering limit reached"))?;
            tabs.push(TabUpdate {
                replaces: Some(tab.id),
                replacement: Some(tab),
            });
        }
        let moved_group = group.as_ref().map(|(before, arriving)| MovedGroup {
            name: before.name.clone(),
            arrived: arriving.name.clone(),
            session: destination.label(),
        });
        let sessions = [source, destination]
            .into_iter()
            .map(|mut session| {
                session.membership = generation;
                session
            })
            .collect();
        Ok(Update {
            sessions,
            tabs,
            groups: group.into_iter().map(|(_, arriving)| arriving).collect(),
            moved_group,
            ..Update::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recovery::{
        catalog::{
            Group, Reader, Record, StreamSource, Tab, publish,
            registry::{
                Change, ChangeStatus, PlaceTab, PlaceTo, PlacementError, Section, TabChange,
                ViewBatch, Work,
                closing::tests::{FailSync, create, named, options, retain, scratch},
                placement::tests::Fixture,
            },
        },
        profile::{transact, transact_request, transact_tab},
    };
    use std::path::Path;

    fn moving(work: &Fixture, names: &str, to: Id) -> Change {
        let membership = |id| {
            let view = work.registry.snapshot(Some(id), None).unwrap().unwrap();
            (id, view.session.membership)
        };
        let item = |tab: PlaceTab| MoveItem {
            at: tab.at,
            base: None,
            checkpoint: None,
        };
        Change::Move(MoveBatch {
            source: membership(work.session),
            destination: membership(to),
            items: work.tabs(names).into_iter().map(item).collect(),
            group: None,
        })
    }

    /// Move the whole group whose tabs the window believes to be `names`.
    fn moving_group(work: &Fixture, names: &str, to: Id, group: Id) -> Change {
        let Change::Move(batch) = moving(work, names, to) else {
            unreachable!()
        };
        Change::Move(MoveBatch {
            group: Some(group),
            ..batch
        })
    }

    /// Move a group, and what is reported about it.
    fn move_group(work: &mut Fixture, names: &str, to: Id, group: Id) -> MovedGroup {
        let request = Id::fresh().unwrap();
        let change = moving_group(work, names, to, group);
        transact_request(&mut work.registry, request, change).unwrap();
        work.registry.moved_group(request).unwrap().clone()
    }

    /// The change is refused with `message` and leaves both sessions as they
    /// were, byte for byte.
    #[track_caller]
    fn refused(work: &mut Fixture, change: Change, message: &str) {
        let before = work.bytes();
        let error = work.change(change).unwrap_err();
        assert_eq!(error.to_string(), message);
        assert_eq!(work.bytes(), before, "{message}");
    }

    /// Give a session `count` more named tabs in one publication.
    fn fill(work: &Fixture, session: Id, count: usize) {
        let path = work.options.root.join("catalog");
        let generation = Reader::open(&path).unwrap().generation + 1;
        let mut rows: Vec<_> = Reader::open(&path).unwrap().collect();
        rows.extend((0..count).map(|index| {
            Ok(Record::Tab(Tab {
                id: Id::fresh().unwrap(),
                session,
                order: 1000 + index as u64,
                membership: generation,
                placement: Placement::Ungrouped,
                kind: TabKind::Named {
                    path: format!("/fill/{index}").into(),
                    diagnostic: String::new(),
                },
                view: None,
            }))
        }));
        publish(&work.options, generation, rows)
            .unwrap()
            .confirmed()
            .unwrap();
    }

    fn focus(work: &Fixture, session: Id) -> Option<Id> {
        let view = work.registry.snapshot(Some(session), None).unwrap();
        view.unwrap().session.focus
    }

    /// C8: pinned and grouped tabs do not move, and the refusal counts them.
    #[test]
    fn pinned_and_grouped_tabs_do_not_move() {
        let mut work = Fixture::new("abcde");
        let to = create(&mut work.registry, "Elsewhere").id;
        work.place("b", PlaceTo::Pinned).unwrap();
        work.grouped("cd", "Docs");
        for (names, message) in [
            ("b", "Unpin or ungroup 1 tab to move"),
            ("c", "Unpin or ungroup 1 tab to move"),
            ("abcde", "Unpin or ungroup 3 tabs to move"),
        ] {
            let before = work.bytes();
            let change = moving(&work, names, to);
            let error = work.change(change).unwrap_err();
            assert_eq!(error.to_string(), message);
            assert_eq!(work.bytes(), before);
        }
        let change = moving(&work, "ae", to);
        work.change(change).unwrap();
        assert_eq!(work.shown(), "*b Docs:c Docs:d");
        work.session = to;
        assert_eq!(work.shown(), "a e");
    }

    /// Stage 08: tabs that move in arrive ungrouped after every tab there, in
    /// their order, although their order in the old session was a lower one.
    #[test]
    fn moved_tabs_arrive_ungrouped_at_the_end() {
        let mut work = Fixture::new("ab");
        let source = work.session;
        let to = create(&mut work.registry, "Elsewhere").id;
        for name in ["/w", "/x", "/y", "/z"] {
            named(&mut work.registry, to, Path::new(name));
        }
        work.session = to;
        work.place("z", PlaceTo::Pinned).unwrap();
        work.grouped("x", "Docs");
        assert_eq!(work.shown(), "*z Docs:x w y");
        for (moved, expected) in [("b", "*z Docs:x w y b"), ("a", "*z Docs:x w y b a")] {
            work.session = source;
            let change = moving(&work, moved, to);
            work.change(change).unwrap();
            work.session = to;
            assert_eq!(work.shown(), expected);
        }
    }

    /// C8: a session whose focus moved away, and a destination without one,
    /// focus their first tab in display order rather than the oldest.
    #[test]
    fn focus_falls_back_to_the_first_tab_shown() {
        let mut work = Fixture::new("abcd");
        let source = work.session;
        let to = create(&mut work.registry, "Elsewhere").id;
        for name in ["/x", "/y", "/z"] {
            named(&mut work.registry, to, Path::new(name));
        }
        work.grouped("c", "Docs");
        work.place("d", PlaceTo::Pinned).unwrap();
        let moved = work.row("a");
        transact(
            &mut work.registry,
            Change::Views(ViewBatch {
                session: source,
                focus: Some(moved.id),
                views: Vec::new(),
            }),
        )
        .unwrap();
        work.session = to;
        work.grouped("z", "Docs");
        let expected = work.row("z").id;
        assert_eq!(focus(&work, to), None);
        work.session = source;

        let change = moving(&work, "a", to);
        work.change(change).unwrap();
        assert_eq!(work.shown(), "*d Docs:c b");
        assert_eq!(focus(&work, source), Some(work.row("d").id));
        assert_eq!(focus(&work, to), Some(expected));
    }

    /// Group move C2: a group arrives with its tabs, their order, its name and
    /// its color. It is the last group there and starts out expanded. Nothing
    /// else moves, and a relaunch reads the same.
    #[test]
    fn a_group_moves_as_a_whole() {
        let mut work = Fixture::new("abcdef");
        let source = work.session;
        let to = create(&mut work.registry, "Elsewhere").id;
        work.session = to;
        for name in ["/x", "/y"] {
            named(&mut work.registry, to, Path::new(name));
        }
        work.grouped("y", "Text");
        let kept = scratch(&mut work.registry, to, "kept");
        retain(&work.options, kept.id, "Not loaded");
        let there = work.rows();

        work.session = source;
        work.place("f", PlaceTo::Pinned).unwrap();
        work.grouped("a", "Rest");
        // Its tabs joined in this order, and not in the order they were opened.
        let docs = work.grouped("d", "Docs");
        work.place("b", PlaceTo::Group(docs)).unwrap();
        work.place("c", PlaceTo::Group(docs)).unwrap();
        work.change(Change::GroupView {
            session: source,
            collapsed: vec![(docs, true)],
        })
        .unwrap();
        assert_eq!(work.shown(), "*f Rest:a Docs:d Docs:b Docs:c e");
        let group = work.group("Docs");
        let stay = ["a", "e", "f"].map(|name| work.row(name));
        let left = ["d", "b", "c"].map(|name| work.row(name));

        let moved = move_group(&mut work, "dbc", to, docs);
        let report = MovedGroup {
            name: "Docs".into(),
            arrived: "Docs".into(),
            session: "Elsewhere".into(),
        };
        assert_eq!(moved, report);
        let mut again = Fixture::new("");
        again.registry = Registry::open(work.options.clone()).unwrap();
        again.options = work.options.clone();
        for work in [&mut work, &mut again] {
            work.session = source;
            assert_eq!(work.shown(), "*f Rest:a e");
            assert_eq!(work.groups().len(), 1);
            assert_eq!(["a", "e", "f"].map(|name| work.row(name)), stay);
            work.session = to;
            assert_eq!(work.shown(), "Text:y Docs:d Docs:b Docs:c x");
            let generation = work.row("d").membership;
            let expected = Group {
                session: to,
                created: generation,
                collapsed: false,
                ..group.clone()
            };
            assert_eq!(work.groups()[1], expected);
            let last = there.iter().map(|tab| tab.order).max().unwrap();
            for (old, order) in left.iter().zip(last + 1..) {
                let expected = Tab {
                    session: to,
                    order,
                    membership: generation,
                    ..old.clone()
                };
                let rows = work.rows();
                assert_eq!(*rows.iter().find(|row| row.id == old.id).unwrap(), expected);
            }
            for old in &there {
                assert!(work.rows().contains(old), "unchanged");
            }
        }
    }

    /// Group move C2: the group is found in the destination whether that one was
    /// created before or after it, and also on the way back.
    #[test]
    fn a_group_moves_to_an_older_and_a_newer_session() {
        let mut work = Fixture::new("abc");
        let home = work.session;
        let older = create(&mut work.registry, "Older").id;
        let docs = work.grouped("bc", "Docs");
        let newer = create(&mut work.registry, "Newer").id;
        for to in [newer, older, home] {
            move_group(&mut work, "bc", to, docs);
            for session in [home, older, newer] {
                work.session = session;
                let rest = if session == home { "a" } else { "" };
                let expected = match (session == to, rest) {
                    (true, "") => "Docs:b Docs:c",
                    (true, _) => "Docs:b Docs:c a",
                    (false, rest) => rest,
                };
                assert_eq!(work.shown(), expected);
                assert_eq!(work.groups().len(), usize::from(session == to));
            }
            work.session = to;
        }
    }

    /// Group move C3: a taken name gets the first free number, whatever the
    /// case of the name that has it.
    #[test]
    fn an_arriving_group_gets_a_free_name() {
        let mut work = Fixture::new("abc");
        let source = work.session;
        let to = create(&mut work.registry, "Elsewhere").id;
        for (name, arrived) in [("a", "Docs"), ("b", "dOCS (2)"), ("c", "Docs (3)")] {
            // The second one is spelled in another case.
            let spelled = arrived.split(' ').next().unwrap();
            let group = work.grouped(name, spelled);
            let moved = move_group(&mut work, name, to, group);
            assert_eq!(
                (moved.name.as_str(), moved.arrived.as_str()),
                (spelled, arrived)
            );
        }
        assert_eq!(work.shown(), "");
        assert_eq!(work.session, source);
        work.session = to;
        assert_eq!(work.shown(), "Docs:a dOCS (2):b Docs (3):c");
    }

    /// Group move C4: a color no group there has is kept. Otherwise the group
    /// gets one that is free, or one of the least used when none is.
    #[test]
    fn an_arriving_group_gets_a_free_color() {
        let color = |work: &Fixture, name: &str| work.group(name).color;
        let new = |name: &str, color| PlaceTo::NewGroup {
            name: name.into(),
            color,
        };
        // Free there, taken there with others free, and all taken.
        for taken in [vec![0, 1], vec![0, 5, 1], (0..8).chain([5]).collect()] {
            let mut work = Fixture::new("m");
            let source = work.session;
            work.place("m", new("Moved", 5)).unwrap();
            assert_eq!(color(&work, "Moved"), 5);
            let group = work.group("Moved").id;
            let to = create(&mut work.registry, "Elsewhere").id;
            work.session = to;
            let mut used = Vec::new();
            for (name, proposed) in ('a'..).zip(&taken) {
                let path = format!("/{name}");
                named(&mut work.registry, to, Path::new(&path));
                let name = name.to_string();
                work.place(&name, new(&name, *proposed)).unwrap();
                used.push(color(&work, &name));
            }
            work.session = source;
            move_group(&mut work, "m", to, group);
            work.session = to;
            let arrived = color(&work, "Moved");
            let times = |color| used.iter().filter(|used| **used == color).count();
            if times(5) == 0 {
                assert_eq!(arrived, 5, "kept");
            }
            let fewest = (0..8).map(times).min().unwrap();
            assert_eq!(times(arrived), fewest, "{arrived} among {used:?}");
        }
    }

    /// Group move C5: whatever blocks the move of one of its tabs blocks the
    /// whole group, with the message a move of tabs has.
    #[test]
    fn a_blocked_group_move_changes_nothing() {
        let start = || {
            let mut work = Fixture::new("abc");
            let to = create(&mut work.registry, "Elsewhere").id;
            let group = work.grouped("ab", "Docs");
            (work, to, group)
        };
        // The number of tabs in the destination does not.
        let (mut work, to, group) = start();
        fill(&work, to, 160);
        move_group(&mut work, "ab", to, group);

        let (mut work, to, group) = start();
        named(&mut work.registry, to, Path::new("/b"));
        let change = moving_group(&work, "ab", to, group);
        refused(&mut work, change, "Path already open in destination");

        let (mut work, to, group) = start();
        let stream = TabChange::Add {
            session: work.session,
            id: Id::fresh().unwrap(),
            kind: NewTab::Stream(StreamSource::Stdin, "s".into()),
        };
        transact_tab(&mut work.registry, stream).unwrap();
        work.place("s", PlaceTo::Group(group)).unwrap();
        let change = moving_group(&work, "abs", to, group);
        refused(&mut work, change, "Cannot move a live stream");

        let (mut work, to, group) = start();
        let mut peer = Registry::open(work.options.clone()).unwrap();
        let at = TabAuthority::from(&work.row("b"));
        peer.claim(at, None, Work::Dirty).unwrap();
        let change = moving_group(&work, "ab", to, group);
        refused(&mut work, change, "Another window has work in this tab");
        peer.release(at, Work::Dirty).unwrap();
        // A save of this window is under way.
        let saving = Work::Transition(Id::fresh().unwrap());
        work.registry.claim(at, None, saving).unwrap();
        let change = moving_group(&work, "ab", to, group);
        refused(&mut work, change, "Finish saving before moving tabs");
        work.registry.release(at, saving).unwrap();
        move_group(&mut work, "ab", to, group);

        let (mut work, to, group) = start();
        let change = moving_group(&work, "ab", to, group);
        named(&mut work.registry, to, Path::new("/x"));
        refused(&mut work, change, "Session tabs changed. Retry Move.");
        // To where it is already.
        let change = moving_group(&work, "ab", work.session, group);
        refused(&mut work, change, "Choose tabs and another session");
    }

    /// Group move C6: the move names the group's tabs as the user saw them. It
    /// is refused when the group has others by now, or is gone.
    #[test]
    fn a_changed_group_is_not_moved() {
        type Peer = fn(&mut Fixture, Id);
        const CHANGED: &str = "Group changed in another window. Try again.";
        const GONE: &str = "That group no longer exists.";
        fn close(work: &mut Fixture, name: &str) {
            let at = TabAuthority::from(&work.row(name));
            let remove = TabChange::Remove { at, content: None };
            work.change(Change::Tab(remove)).unwrap();
        }
        let changes: [(&str, Peer, &str); 8] = [
            (
                "adds a tab",
                |work, id| drop(work.place("c", PlaceTo::Group(id))),
                CHANGED,
            ),
            (
                "removes one",
                |work, _| drop(work.place("a", PlaceTo::Ungrouped)),
                CHANGED,
            ),
            ("closes one", |work, _| close(work, "b"), CHANGED),
            (
                "swaps one",
                |work, id| {
                    work.place("c", PlaceTo::Group(id)).unwrap();
                    work.place("a", PlaceTo::Ungrouped).unwrap();
                },
                CHANGED,
            ),
            (
                "puts the first one last",
                |work, id| {
                    work.place("a", PlaceTo::Ungrouped).unwrap();
                    work.place("a", PlaceTo::Group(id)).unwrap();
                },
                CHANGED,
            ),
            (
                "ungroups all",
                |work, id| {
                    let (session, section) = (work.session, Section::Group(id));
                    work.change(Change::Dissolve { session, section }).unwrap();
                },
                GONE,
            ),
            (
                "closes all",
                |work, _| {
                    close(work, "a");
                    close(work, "b");
                },
                GONE,
            ),
            (
                "moves it away",
                |work, id| {
                    let third = create(&mut work.registry, "Third").id;
                    move_group(work, "ab", third, id);
                },
                GONE,
            ),
        ];
        for (what, change, message) in changes {
            let mut work = Fixture::new("abc");
            let to = create(&mut work.registry, "Elsewhere").id;
            let group = work.grouped("ab", "Docs");
            let request = moving_group(&work, "ab", to, group);
            change(&mut work, group);
            let before = work.bytes();
            let error = work.change(request).unwrap_err();
            assert_eq!(error.to_string(), message, "{what}");
            assert!(PlacementError::of(&error).is_some(), "{what}");
            assert_eq!(work.bytes(), before, "{what}");
        }

        // Only the whole group is accepted, and no tab from outside it.
        let mut work = Fixture::new("abcd");
        let to = create(&mut work.registry, "Elsewhere").id;
        let group = work.grouped("ab", "Docs");
        work.grouped("c", "Text");
        for names in ["a", "b", "abc", "abd", "c", "d", ""] {
            let change = moving_group(&work, names, to, group);
            refused(&mut work, change, CHANGED);
        }
        // A rename does not change which tabs it has.
        let change = moving_group(&work, "ab", to, group);
        work.change(Change::RenameGroup {
            session: work.session,
            id: group,
            expected_name: "Docs".into(),
            name: "Notes".into(),
        })
        .unwrap();
        work.change(change).unwrap();
        work.session = to;
        assert_eq!(work.shown(), "Notes:a Notes:b");
    }

    /// A move that was not confirmed when it was made is found by its receipt.
    /// It is not made twice, and is still reported.
    #[test]
    fn an_uncertain_group_move_is_resolved_by_its_receipt() {
        let mut work = Fixture::new("ab");
        let to = create(&mut work.registry, "Elsewhere").id;
        let group = work.grouped("ab", "Docs");
        let change = moving_group(&work, "ab", to, group);
        let root = work.options.root.clone();
        work.registry = Registry::open(crate::recovery::Options {
            faults: Some(std::sync::Arc::new(FailSync::default())),
            ..options(root.parent().unwrap())
        })
        .unwrap();
        let request = Id::fresh().unwrap();
        let status = work.registry.change(request, change).unwrap();
        assert!(matches!(status, ChangeStatus::Uncertain { .. }));
        let generation = work.registry.resolve(request).unwrap();
        assert_eq!(work.registry.moved_group(request).unwrap().arrived, "Docs");
        let rows = work.registry.finish_move(request).unwrap();
        assert!(rows.iter().all(|row| row.membership == generation));
        assert!(work.registry.moved_group(Id::fresh().unwrap()).is_none());
        assert_eq!(work.shown(), "");
        work.session = to;
        assert_eq!(work.shown(), "Docs:a Docs:b");
        assert_eq!(work.group("Docs").created, generation);
    }
}
