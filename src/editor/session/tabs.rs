//! The tabs of a window, in the order that they have on screen.

use super::{Tab, TabId};
use crate::recovery::Id;
use std::{
    cell::RefCell,
    collections::HashMap,
    ops::{Deref, DerefMut},
};

/// A window's open tabs. It is a list that also knows where each tab is, so
/// that finding one by its ID takes no longer with thousands of them.
#[derive(Default)]
pub(in crate::editor) struct Tabs {
    list: Vec<Tab>,
    /// Every tab of the list, with the place where it was seen last. Tabs move
    /// when others are sorted or removed, so [`Self::place`] checks it.
    places: RefCell<HashMap<TabId, usize>>,
}

impl Tabs {
    pub(in crate::editor) fn push(&mut self, tab: Tab) {
        self.places.get_mut().insert(tab.id, self.list.len());
        self.list.push(tab);
    }

    pub(in crate::editor) fn remove(&mut self, place: usize) -> Tab {
        let tab = self.list.remove(place);
        self.places.get_mut().remove(&tab.id);
        tab
    }

    /// Where the tab with this ID is.
    pub(in crate::editor) fn place(&self, id: TabId) -> Option<usize> {
        let mut places = self.places.borrow_mut();
        let place = *places.get(&id)?;
        if self.list.get(place).is_some_and(|tab| tab.id == id) {
            return Some(place);
        }
        places.clear();
        places.extend(
            self.list
                .iter()
                .zip(0..)
                .map(|(tab, place)| (tab.id, place)),
        );
        places.get(&id).copied()
    }

    /// The tab with this ID.
    pub(in crate::editor) fn with_id(&self, id: TabId) -> Option<&Tab> {
        self.place(id).map(|place| &self.list[place])
    }

    /// The tab with this ID.
    pub(in crate::editor) fn with_id_mut(&mut self, id: TabId) -> Option<&mut Tab> {
        self.place(id).map(|place| &mut self.list[place])
    }

    /// The tabs that have a row in the catalog, by the ID of that row.
    pub(in crate::editor) fn by_row(&self) -> HashMap<Id, TabId> {
        let row = |tab: &Tab| Some((tab.shared.as_ref()?.row().id, tab.id));
        self.list.iter().filter_map(row).collect()
    }
}

/// Tabs may change places through this. They are added and removed with
/// [`Tabs::push`] and [`Tabs::remove`] only.
impl DerefMut for Tabs {
    fn deref_mut(&mut self) -> &mut [Tab] {
        &mut self.list
    }
}

impl Deref for Tabs {
    type Target = [Tab];

    fn deref(&self) -> &[Tab] {
        &self.list
    }
}
