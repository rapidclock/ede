//! Validate catalog relationships without retaining all profile records in RAM.

use super::{Binding, Reader, Record, TabKind, valid_custom_name};
use crate::recovery::{Catalog as LegacyCatalog, Id, PAGE_ENTRIES, invalid};
use std::{
    collections::{HashMap, HashSet},
    io,
    os::unix::ffi::OsStrExt,
    path::Path,
};
use unicase::UniCase;

/// A private catalog stays pinned under the caller's registry lock throughout validation.
pub(super) fn validate(path: &Path) -> io::Result<u64> {
    let mut records = Reader::open(path)?;
    let generation = records.generation;
    let mut start = 0;
    loop {
        let mut batch = Batch::default();
        let mut count = 0;
        for row in records.by_ref().take(PAGE_ENTRIES) {
            let row = row?;
            validate_record(&row, generation, start + count == 0)?;
            batch.add(&row)?;
            count += 1;
        }
        if count == 0 {
            return Ok(generation);
        }
        let end = start + count;
        for (index, row) in Reader::open(path)?.enumerate() {
            batch.check(&row?, index >= end)?;
        }
        batch.finish()?;
        start = end;
    }
}

fn validate_record(row: &Record, generation: u64, first: bool) -> io::Result<()> {
    let revision = |value| (1..=generation).contains(&value);
    let valid = match row {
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
        Record::Receipt(receipt) => !first && revision(receipt.generation),
    };
    if valid {
        Ok(())
    } else {
        Err(invalid("Invalid session catalog record"))
    }
}

/// Check uniqueness with a bounded batch of keys and references with a streamed scan.
#[derive(Default)]
struct Batch {
    identities: HashSet<Id>,
    ordinals: HashSet<u64>,
    names: HashSet<UniCase<String>>,
    orders: HashSet<(Id, u64)>,
    receipts: HashSet<Id>,
    destinations: HashSet<Id>,
    focus: HashSet<(Id, Id)>,
    ordinary: HashMap<Id, usize>,
}

impl Batch {
    fn add(&mut self, row: &Record) -> io::Result<()> {
        let unique = match row {
            Record::Session(session) => {
                self.ordinary.insert(session.id, 0);
                if let Some(focus) = session.focus {
                    self.focus.insert((session.id, focus));
                }
                self.identities.insert(session.id)
                    && self.ordinals.insert(session.ordinal)
                    && session
                        .name
                        .as_ref()
                        .is_none_or(|name| self.names.insert(UniCase::new(name.clone())))
            }
            Record::Tab(tab) => {
                self.destinations.insert(tab.session);
                self.identities.insert(tab.id) && self.orders.insert((tab.session, tab.order))
            }
            Record::Receipt(receipt) => self.receipts.insert(receipt.instance),
        };
        check_unique(unique)
    }

    fn check(&mut self, row: &Record, later: bool) -> io::Result<()> {
        let unique = match row {
            Record::Session(session) => {
                self.destinations.remove(&session.id);
                !later
                    || (!self.identities.contains(&session.id)
                        && !self.ordinals.contains(&session.ordinal)
                        && session
                            .name
                            .as_ref()
                            .is_none_or(|name| !self.names.contains(&UniCase::new(name.clone()))))
            }
            Record::Tab(tab) => {
                self.focus.remove(&(tab.session, tab.id));
                if !matches!(tab.kind, TabKind::Scratch { recovery: true, .. })
                    && let Some(count) = self.ordinary.get_mut(&tab.session)
                {
                    *count += 1;
                    if *count > crate::TAB_LIMIT {
                        return Err(invalid("Session has too many ordinary tabs"));
                    }
                }
                !later
                    || (!self.identities.contains(&tab.id)
                        && !self.orders.contains(&(tab.session, tab.order)))
            }
            Record::Receipt(receipt) => !later || !self.receipts.contains(&receipt.instance),
        };
        check_unique(unique)
    }

    fn finish(self) -> io::Result<()> {
        if self.destinations.is_empty() && self.focus.is_empty() {
            Ok(())
        } else {
            Err(invalid("Session catalog has an invalid reference"))
        }
    }
}

fn check_unique(unique: bool) -> io::Result<()> {
    if unique {
        Ok(())
    } else {
        Err(invalid("Duplicate session catalog metadata"))
    }
}

/// Legacy retired rows must also be well-formed before the version switch.
pub(super) fn validate_legacy(path: &Path) -> io::Result<u64> {
    let mut legacy = LegacyCatalog::open(path)?;
    let generation = legacy.generation;
    let mut end = 0;
    loop {
        let mut ids = HashSet::with_capacity(PAGE_ENTRIES);
        for entry in legacy.by_ref().take(PAGE_ENTRIES) {
            let entry = entry?;
            if entry.group == 0
                || entry.group > generation
                || (!entry.retired
                    && (entry.object == Id::default() || entry.creator == Id::default()))
            {
                return Err(invalid("Invalid legacy scratch metadata"));
            }
            check_unique(ids.insert(entry.id))?;
            end += 1;
        }
        if ids.is_empty() {
            return Ok(generation);
        }
        for entry in LegacyCatalog::open(path)?.skip(end) {
            check_unique(!ids.contains(&entry?.id))?;
        }
    }
}
