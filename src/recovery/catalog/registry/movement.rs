//! Admit and publish a bounded batch against one locked catalog generation.

use super::{
    NewTab, Reader, Record, Registry, ScratchCheckpoint, SessionUpdate, TabAuthority, TabUpdate,
    Update, invalid, tabs,
};
use crate::recovery::{Id, View, catalog::TabKind};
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
        let mut first_source = None;
        let mut first_target = None;
        let mut order = 0;
        let mut count = 0;
        let moved = |id| batch.items.iter().any(|item| item.at.id == id);
        for record in Reader::open(path)? {
            let Record::Tab(tab) = record? else { continue };
            let retained = matches!(tab.kind, TabKind::Scratch { recovery: true, .. });
            if tab.session == destination.id {
                order = order.max(
                    tab.order
                        .checked_add(1)
                        .ok_or_else(|| invalid("Tab ordering limit reached"))?,
                );
                if !retained {
                    count += 1;
                    first_target = Some(first_target.map_or((tab.order, tab.id), |old| {
                        std::cmp::min(old, (tab.order, tab.id))
                    }));
                }
                if let TabKind::Named { path, .. } = tab.kind {
                    paths.insert(path.into_os_string());
                }
            } else if tab.session == source.id && !retained && !moved(tab.id) {
                first_source = Some(first_source.map_or((tab.order, tab.id), |old| {
                    std::cmp::min(old, (tab.order, tab.id))
                }));
            }
        }
        if count + batch.items.len() > crate::TAB_LIMIT {
            return Err(io::Error::other(format!(
                "Destination exceeds {}",
                *crate::OPEN_TAB_LIMIT
            )));
        }
        source.focus = source
            .focus
            .filter(|id| !moved(*id))
            .or_else(|| first_source.map(|(_, id)| id));
        destination.focus = destination
            .focus
            .or_else(|| first_target.map(|(_, id)| id))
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
            removed: None,
        })
    }
}
