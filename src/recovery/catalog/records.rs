//! The records of a catalog in memory, in the order of the file, and the rules
//! that they keep together.
//!
//! Every session, tab and group of the profile is here, so looking one up
//! reads no file. Changes come as [`Operation`]s. [`Records::apply`] makes
//! those of one change and checks what they touch and what refers to it; when
//! the result breaks a rule, nothing is changed. [`Records::audit`] checks
//! everything, which is done once for each file that is read.

use super::{
    Binding, Group, Placement, Receipt, Record, Session, Tab, TabKind,
    groups::{COLORS, valid_stored_name},
    journal::{Key, Operation},
    valid_custom_name,
};
use crate::recovery::{Id, invalid};
use std::{
    collections::{BTreeMap, HashMap, hash_map::Entry},
    hash::Hash,
    io,
    os::unix::ffi::OsStrExt,
};
use unicase::UniCase;

/// All records of one generation.
#[derive(Default)]
pub(super) struct Records {
    /// By place: a record that is added, and a tab or group that is replaced,
    /// gets the place after the last. A replaced session keeps its place, so
    /// the default session stays first and each session before its tabs.
    rows: BTreeMap<u64, Record>,
    /// The place after the last.
    next: u64,
    /// The places of sessions, tabs and groups, which share one set of IDs.
    places: HashMap<Id, u64>,
    /// The places of receipts, by their Instance.
    receipts: HashMap<Id, u64>,
    uses: Uses,
}

/// How many records use what only one may, and how many tabs belong
/// together. A change can pass through states that break a rule, such as two
/// tabs that swap their orders, so more than one use is noticed only when a
/// change is complete.
#[derive(Default)]
struct Uses {
    ordinals: HashMap<u64, usize>,
    names: HashMap<UniCase<String>, usize>,
    /// Tabs by their session and order.
    orders: HashMap<(Id, u64), usize>,
    group_names: HashMap<(Id, UniCase<String>), usize>,
    /// Tabs of a session: all, and those that count as open.
    tabs: HashMap<Id, usize>,
    ordinary: HashMap<Id, usize>,
    /// Tabs in a group, by their session and the group.
    members: HashMap<(Id, Id), usize>,
}

impl Uses {
    fn count(&mut self, record: &Record, add: bool) {
        fn count<K: Eq + Hash>(uses: &mut HashMap<K, usize>, key: K, add: bool) {
            match uses.entry(key) {
                Entry::Occupied(entry) if !add && *entry.get() == 1 => {
                    entry.remove();
                }
                Entry::Occupied(mut entry) if add => *entry.get_mut() += 1,
                Entry::Occupied(mut entry) => *entry.get_mut() -= 1,
                Entry::Vacant(entry) if add => {
                    entry.insert(1);
                }
                Entry::Vacant(_) => unreachable!("a record is counted when it is added"),
            }
        }
        match record {
            Record::Session(session) => {
                count(&mut self.ordinals, session.ordinal, add);
                if let Some(name) = &session.name {
                    count(&mut self.names, UniCase::new(name.clone()), add);
                }
            }
            Record::Tab(tab) => {
                count(&mut self.orders, (tab.session, tab.order), add);
                count(&mut self.tabs, tab.session, add);
                if !tab.kind.is_retained() {
                    count(&mut self.ordinary, tab.session, add);
                }
                if let Placement::Group(group) = tab.placement {
                    count(&mut self.members, (tab.session, group), add);
                }
            }
            Record::Group(group) => {
                let name = UniCase::new(group.name.clone());
                count(&mut self.group_names, (group.session, name), add);
            }
            Record::Receipt(_) => {}
        }
    }
}

/// How to take a change back: for each operation, last first, the identity it
/// touched and the record that had it before, with its place.
#[derive(Default)]
#[must_use]
pub(super) struct Undo {
    steps: Vec<(Key, Option<(u64, Record)>)>,
    next: u64,
}

impl Records {
    pub(super) fn iter(&self) -> impl Iterator<Item = &Record> + Clone {
        self.rows.values()
    }

    pub(super) fn sessions(&self) -> impl Iterator<Item = &Session> + Clone {
        self.iter().filter_map(|row| match row {
            Record::Session(session) => Some(session),
            _ => None,
        })
    }

    pub(super) fn tabs(&self) -> impl Iterator<Item = &Tab> + Clone {
        self.iter().filter_map(|row| match row {
            Record::Tab(tab) => Some(tab),
            _ => None,
        })
    }

    pub(super) fn groups(&self) -> impl Iterator<Item = &Group> + Clone {
        self.iter().filter_map(|row| match row {
            Record::Group(group) => Some(group),
            _ => None,
        })
    }

    pub(super) fn receipts(&self) -> impl Iterator<Item = &Receipt> {
        self.receipts.values().map(|place| match &self.rows[place] {
            Record::Receipt(receipt) => receipt,
            _ => unreachable!("only receipts have these places"),
        })
    }

    pub(super) fn session(&self, id: Id) -> Option<&Session> {
        match self.shared(id)? {
            Record::Session(session) => Some(session),
            _ => None,
        }
    }

    pub(super) fn tab(&self, id: Id) -> Option<&Tab> {
        match self.shared(id)? {
            Record::Tab(tab) => Some(tab),
            _ => None,
        }
    }

    pub(super) fn receipt(&self, instance: Id) -> Option<&Receipt> {
        match self.get(Key::Receipt(instance))?.1 {
            Record::Receipt(receipt) => Some(receipt),
            _ => None,
        }
    }

    /// Whether a session, tab or group has this ID.
    pub(super) fn is_taken(&self, id: Id) -> bool {
        self.places.contains_key(&id)
    }

    /// How many tabs `session` has open, those that Recovery retains left out.
    pub(super) fn ordinary(&self, session: Id) -> usize {
        self.uses.ordinary.get(&session).copied().unwrap_or(0)
    }

    /// How many tabs of `session` are in its group `group`.
    pub(super) fn members(&self, session: Id, group: Id) -> usize {
        self.uses
            .members
            .get(&(session, group))
            .copied()
            .unwrap_or(0)
    }

    /// The session, tab or group with this ID.
    fn shared(&self, id: Id) -> Option<&Record> {
        self.places.get(&id).map(|place| &self.rows[place])
    }

    /// The record with this identity and its place.
    fn get(&self, key: Key) -> Option<(u64, &Record)> {
        let place = match key {
            Key::Receipt(instance) => self.receipts.get(&instance),
            Key::Session(id) | Key::Tab(id) | Key::Group(id) => self.places.get(&id),
        };
        let place = *place?;
        let record = &self.rows[&place];
        (Key::of(record) == key).then_some((place, record))
    }

    /// Add the next record of a file. Its identity must be a new one. The
    /// other rules are left to [`Self::audit`].
    pub(super) fn push(&mut self, record: Record) -> io::Result<()> {
        self.insert(self.next, record)
    }

    fn insert(&mut self, place: u64, record: Record) -> io::Result<()> {
        let places = match Key::of(&record) {
            Key::Receipt(instance) => self.receipts.entry(instance),
            Key::Session(id) | Key::Tab(id) | Key::Group(id) => self.places.entry(id),
        };
        let Entry::Vacant(entry) = places else {
            return Err(duplicate());
        };
        entry.insert(place);
        self.uses.count(&record, true);
        self.rows.insert(place, record);
        self.next = self.next.max(place + 1);
        Ok(())
    }

    fn remove(&mut self, key: Key) -> Option<(u64, Record)> {
        let (place, _) = self.get(key)?;
        match key {
            Key::Receipt(instance) => self.receipts.remove(&instance),
            Key::Session(id) | Key::Tab(id) | Key::Group(id) => self.places.remove(&id),
        };
        let record = self.rows.remove(&place)?;
        self.uses.count(&record, false);
        Some((place, record))
    }

    /// Make a change, which gives the records `generation`. A change that
    /// cannot be made, or that breaks a rule, leaves everything as it was.
    pub(super) fn apply(
        &mut self,
        operations: Vec<Operation>,
        generation: u64,
    ) -> io::Result<Undo> {
        let mut undo = Undo {
            steps: Vec::with_capacity(operations.len()),
            next: self.next,
        };
        let made = operations.into_iter().try_for_each(|operation| {
            let (key, record) = match operation {
                Operation::Put(record) => (Key::of(&record), Some(record)),
                Operation::Remove(key) => (key, None),
            };
            let before = self.remove(key);
            let place = match &before {
                Some((place, Record::Session(_))) => *place,
                _ => self.next,
            };
            let missing = before.is_none();
            undo.steps.push((key, before));
            match record {
                Some(record) => self.insert(place, record),
                None if missing => Err(reference()),
                None => Ok(()),
            }
        });
        match made.and_then(|()| self.check(&undo, generation)) {
            Ok(()) => Ok(undo),
            Err(error) => {
                self.revert(undo);
                Err(error)
            }
        }
    }

    /// Take back the last change that was made.
    pub(super) fn revert(&mut self, undo: Undo) {
        for (key, before) in undo.steps.into_iter().rev() {
            self.remove(key);
            if let Some((place, record)) = before {
                self.insert(place, record)
                    .expect("the identity was free before");
            }
        }
        self.next = undo.next;
    }

    /// Check every record of a catalog with this generation.
    pub(super) fn audit(&self, generation: u64) -> io::Result<()> {
        self.check_first()?;
        for (place, record) in &self.rows {
            self.check_record(*place, record, generation)?;
        }
        self.iter().try_for_each(|row| self.check_references(row))
    }

    /// Check what a change touched, and what refers to that.
    fn check(&self, change: &Undo, generation: u64) -> io::Result<()> {
        self.check_first()?;
        for (key, _) in &change.steps {
            if let Some((place, record)) = self.get(*key) {
                self.check_record(place, record, generation)?;
            }
        }
        for (key, before) in &change.steps {
            let after = self.get(*key).map(|(_, record)| record);
            for record in before.iter().map(|(_, record)| record).chain(after) {
                self.check_references(record)?;
            }
        }
        Ok(())
    }

    fn check_first(&self) -> io::Result<()> {
        match self.iter().next() {
            Some(Record::Session(Session { ordinal: 0, .. })) => Ok(()),
            _ => Err(invalid_record()),
        }
    }

    /// What a record says by itself, and that no other one has what is its own.
    fn check_record(&self, place: u64, row: &Record, generation: u64) -> io::Result<()> {
        let first = self.rows.keys().next() == Some(&place);
        if !is_valid(row, generation, first) {
            return Err(invalid_record());
        }
        let uses = &self.uses;
        let unique = match row {
            Record::Session(session) => {
                uses.ordinals[&session.ordinal] == 1
                    && session
                        .name
                        .as_ref()
                        .is_none_or(|name| uses.names[&UniCase::new(name.clone())] == 1)
            }
            Record::Tab(tab) => {
                if self.ordinary(tab.session) > crate::TAB_LIMIT {
                    return Err(invalid("Session has too many ordinary tabs"));
                }
                uses.orders[&(tab.session, tab.order)] == 1
            }
            Record::Group(group) => {
                uses.group_names[&(group.session, UniCase::new(group.name.clone()))] == 1
            }
            Record::Receipt(_) => true,
        };
        if unique { Ok(()) } else { Err(duplicate()) }
    }

    /// Whether what `row` refers to, and what refers to it, is there. It may be
    /// a record that a change has replaced or removed.
    fn check_references(&self, row: &Record) -> io::Result<()> {
        let valid = match row {
            Record::Session(before) => match self.session(before.id) {
                Some(session) => self.has_focus(session),
                None => !self.uses.tabs.contains_key(&before.id),
            },
            Record::Tab(tab) => {
                let session = self.session(tab.session);
                session.map_or(!self.uses.tabs.contains_key(&tab.session), |session| {
                    self.has_focus(session)
                }) && match tab.placement {
                    Placement::Group(group) => self.is_whole(tab.session, group),
                    _ => true,
                }
            }
            Record::Group(group) => self.is_whole(group.session, group.id),
            Record::Receipt(_) => true,
        };
        if valid { Ok(()) } else { Err(reference()) }
    }

    /// Whether the session's focus is one of its tabs, if it has one.
    fn has_focus(&self, session: &Session) -> bool {
        let focus = session.focus.map(|focus| self.tab(focus));
        focus.is_none_or(|tab| tab.is_some_and(|tab| tab.session == session.id))
    }

    /// Whether the group is there exactly if it has tabs in the session.
    fn is_whole(&self, session: Id, group: Id) -> bool {
        let exists = match self.shared(group) {
            Some(Record::Group(group)) => group.session == session,
            _ => false,
        };
        exists == (self.members(session, group) > 0)
    }
}

/// Whether a record is possible in a catalog with this generation.
fn is_valid(row: &Record, generation: u64, first: bool) -> bool {
    let revision = |value| (1..=generation).contains(&value);
    match row {
        Record::Session(session) => {
            (session.ordinal == 0) == first
                && (!first || session.name.is_none())
                && revision(session.created)
                && revision(session.membership)
                && session.created <= session.membership
                && session.name.as_deref().is_none_or(valid_custom_name)
        }
        Record::Tab(tab) => {
            !first
                && revision(tab.membership)
                && (tab.placement == Placement::Ungrouped || !tab.kind.is_retained())
                && match &tab.kind {
                    TabKind::Named { path, .. } => {
                        path.is_absolute()
                            && !path.as_os_str().as_bytes().contains(&0)
                            && tab
                                .view
                                .is_none_or(|view| matches!(view.binding, Binding::Named(_)))
                    }
                    TabKind::Scratch { content, .. } => {
                        revision(*content)
                            && tab
                                .view
                                .is_none_or(|view| view.binding == Binding::Scratch(*content))
                    }
                    TabKind::Stream { label, .. } => !label.is_empty() && tab.view.is_none(),
                }
        }
        // Reading it has already refused a group without an ID.
        Record::Group(group) => {
            !first
                && revision(group.created)
                && group.color < COLORS
                && valid_stored_name(&group.name)
        }
        Record::Receipt(receipt) => !first && revision(receipt.generation),
    }
}

fn invalid_record() -> io::Error {
    invalid("Invalid session catalog record")
}

fn duplicate() -> io::Error {
    invalid("Duplicate session catalog metadata")
}

fn reference() -> io::Error {
    invalid("Session catalog has an invalid reference")
}
