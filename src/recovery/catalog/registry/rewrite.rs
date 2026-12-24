//! What ede 0.4 made of a change, for tests.
//!
//! It rewrote the whole catalog for each one. This is that code as it was,
//! with the records in a list instead of a file. Every change that any test
//! publishes is compared with it, so that the order and the contents of the
//! records stay what older versions know.

use super::{Id, Placement, Receipt, Record, Records, Tab, Update, instance_is_live};
use crate::recovery::catalog::codec;
use std::{collections::HashSet, path::Path};

/// The groups that still have a tab once `update` is applied.
fn occupied_groups(update: &Update, rows: &[Record]) -> HashSet<Id> {
    let mut occupied = HashSet::new();
    let mut keep = |tab: &Tab| {
        if let Placement::Group(group) = tab.placement {
            occupied.insert(group);
        }
    };
    for row in rows {
        if let Record::Tab(tab) = row
            && !update.tabs.iter().any(|t| t.replaces == Some(tab.id))
        {
            keep(tab);
        }
    }
    update
        .tabs
        .iter()
        .filter_map(|t| t.replacement.as_ref())
        .for_each(keep);
    occupied
}

/// The records after `update` and its `receipt`, as a reader decodes them.
pub(super) fn rewritten(
    rows: &Records,
    update: &Update,
    receipt: Receipt,
    instances: &Path,
) -> Vec<Record> {
    let created = update.sessions.iter();
    let created: Vec<_> = created
        .filter(|session| rows.session(session.id).is_none())
        .map(|session| Record::Session(session.clone()))
        .collect();
    let rows: Vec<Record> = rows.iter().cloned().collect();
    let occupied = occupied_groups(update, &rows);
    let rows = rows.into_iter().filter_map(|row| match row {
        Record::Receipt(old) if old.instance == receipt.instance => None,
        Record::Receipt(old) => instance_is_live(instances, old.instance)
            .unwrap()
            .then_some(Record::Receipt(old)),
        Record::Session(old) if update.removed == Some(old.id) => None,
        Record::Session(old) => Some(Record::Session(
            update
                .sessions
                .iter()
                .find(|s| s.id == old.id)
                .cloned()
                .unwrap_or(old),
        )),
        Record::Tab(old) if update.tabs.iter().any(|t| t.replaces == Some(old.id)) => None,
        Record::Group(old)
            if !occupied.contains(&old.id) || update.groups.iter().any(|g| g.id == old.id) =>
        {
            None
        }
        row => Some(row),
    });
    let groups = update.groups.iter().chain(&update.created_group);
    let groups = groups.filter(|group| occupied.contains(&group.id));
    rows.chain(created)
        .chain(groups.map(|g| Record::Group(g.clone())))
        .chain(
            update
                .tabs
                .iter()
                .filter_map(|t| t.replacement.clone())
                .map(Record::Tab),
        )
        .chain([Record::Receipt(receipt)])
        .map(|record| {
            let mut bytes = Vec::new();
            codec::write_record(&mut bytes, record).unwrap();
            codec::read_payload(&bytes[4..]).unwrap()
        })
        .collect()
}
