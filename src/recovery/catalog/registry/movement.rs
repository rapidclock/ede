//! Admit and publish a bounded batch against one locked catalog generation.

use super::{
    NewTab, Placement, Reader, Record, Registry, ScratchCheckpoint, SessionUpdate, TabAuthority,
    TabUpdate, Update, invalid, tabs,
};
use crate::recovery::{
    Id, View,
    catalog::{TabKind, groups::DisplayOrder},
};
use std::{collections::HashSet, io, path::Path};

/// The two membership revisions shown when the user chose a destination.
pub(crate) struct MoveBatch {
    pub(crate) source: (Id, u64),
    pub(crate) destination: (Id, u64),
    pub(crate) items: Vec<MoveItem>,
}

/// Source authority and an optional newly prepared immutable scratch.
pub(crate) struct MoveItem {
    pub(crate) at: TabAuthority,
    pub(crate) base: Option<u64>,
    pub(crate) checkpoint: Option<(ScratchCheckpoint, View)>,
}

/// Why `placed` pinned or grouped tabs cannot move to another session. The
/// terminal gives the same reason before it asks for a destination.
pub(crate) fn blocked_move(placed: usize) -> String {
    let tabs = if placed == 1 { "tab" } else { "tabs" };
    format!("Unpin or ungroup {placed} {tabs} to move")
}

impl Registry {
    /// No object becomes reachable until all rows and both session records pass admission.
    pub(super) fn prepare_move(
        &self,
        path: &Path,
        generation: u64,
        batch: MoveBatch,
    ) -> io::Result<Update> {
        let mut source = tabs::require_session(path, batch.source.0)?;
        let mut destination = tabs::require_session(path, batch.destination.0)?;
        if source.id == destination.id
            || batch.items.is_empty()
            || batch.items.len() > crate::TAB_LIMIT
        {
            return Err(invalid("Choose tabs and another session"));
        }
        if source.membership != batch.source.1 || destination.membership != batch.destination.1 {
            return Err(io::Error::other("Session tabs changed. Retry Move."));
        }
        let mut paths = HashSet::new();
        // The tabs either session could show first, with their placement.
        let mut staying = Vec::new();
        let mut present = Vec::new();
        let mut groups = Vec::new();
        let mut placed = 0;
        let mut order = 0;
        let moved = |id| batch.items.iter().any(|item| item.at.id == id);
        for record in Reader::open(path)? {
            let tab = match record? {
                Record::Tab(tab) => tab,
                Record::Group(group) => {
                    groups.push(group);
                    continue;
                }
                _ => continue,
            };
            let ordinary = !tab.kind.is_retained();
            if tab.session == destination.id {
                order = order.max(tabs::order_after(tab.order)?);
                if ordinary {
                    present.push((tab.id, tab.placement, tab.order));
                }
                if let TabKind::Named { path, .. } = tab.kind {
                    paths.insert(path.into_os_string());
                }
            } else if tab.session == source.id && ordinary {
                if !moved(tab.id) {
                    staying.push((tab.id, tab.placement, tab.order));
                } else if tab.placement != Placement::Ungrouped {
                    placed += 1;
                }
            }
        }
        if placed > 0 {
            return Err(io::Error::other(blocked_move(placed)));
        }
        if present.len() + batch.items.len() > crate::TAB_LIMIT {
            return Err(io::Error::other(format!(
                "Destination exceeds {}",
                *crate::OPEN_TAB_LIMIT
            )));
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
        let mut previous = None;
        let mut accepted = Vec::with_capacity(batch.items.len());
        for item in batch.items {
            let tab = tabs::require_tab(path, item.at)?;
            if tab.session != source.id || previous.is_some_and(|old| tab.order <= old) {
                return Err(invalid("Source order changed. Retry Move."));
            }
            previous = Some(tab.order);
            self.check_move_claims(item.at)?;
            match &tab.kind {
                TabKind::Named { path, .. } if item.base.is_none() && item.checkpoint.is_none() => {
                    self.check_peer_path(path)?;
                    if !paths.insert(path.as_os_str().to_owned()) {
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
                _ => return Err(invalid("Cannot move a live stream")),
            }
            accepted.push((tab, item.checkpoint));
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
        let sessions = [source, destination]
            .into_iter()
            .map(|mut session| {
                session.membership = generation;
                SessionUpdate {
                    replaces: Some(session.id),
                    session,
                }
            })
            .collect();
        Ok(Update {
            sessions,
            tabs,
            ..Update::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recovery::{
        catalog::registry::{
            Change, PlaceTo, ViewBatch,
            closing::tests::{create, named},
            placement::tests::Fixture,
        },
        profile::transact,
    };

    fn moving(work: &Fixture, names: &str, to: Id) -> Change {
        let membership = |id| {
            let view = work.registry.snapshot(Some(id), None).unwrap().unwrap();
            (id, view.session.membership)
        };
        let item = |tab: super::super::PlaceTab| MoveItem {
            at: tab.at,
            base: None,
            checkpoint: None,
        };
        Change::Move(MoveBatch {
            source: membership(work.session),
            destination: membership(to),
            items: work.tabs(names).into_iter().map(item).collect(),
        })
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
}
