//! What ede 0.4 did, for tests: parts of its code that must stay as they were.
//!
//! It rewrote the whole catalog for each change. [`rewritten`] is that, with
//! the records in a list instead of a file. Every change that any test
//! publishes is compared with it, so that the order and the contents of the
//! records stay what older versions know. [`Reader`] and [`upgrade_locked`]
//! are what it reads a catalog with and how it starts, and [`check_tab_count`]
//! is a part of its check of the whole catalog.

use super::{Id, Placement, Receipt, Record, Records, Tab, Update, instance_is_live};
use crate::recovery::{
    Options,
    catalog::{codec, invalid, read_magic},
    private_open,
};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, BufReader, Read},
    path::Path,
};

mod records;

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

fn truncated(error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::UnexpectedEof {
        invalid("Recovery catalog is damaged or truncated; existing data retained")
    } else {
        error
    }
}

/// Reads the catalogs of ede 0.2 to 0.4.
pub(super) struct Reader {
    input: BufReader<File>,
    pub(super) generation: u64,
    remaining: u64,
    bytes_remaining: u64,
}

impl Reader {
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        let file = private_open(path, false)?;
        let length = file.metadata()?.len();
        let mut input = BufReader::with_capacity(64 << 10, file);
        let mut header = [0; 24];
        input.read_exact(&mut header).map_err(truncated)?;
        if &header[..8] != b"EDECAT02" {
            return Err(invalid("Unsupported session catalog"));
        }
        let generation = u64::from_le_bytes(header[8..16].try_into().unwrap());
        let remaining = u64::from_le_bytes(header[16..24].try_into().unwrap());
        let bytes_remaining = length - 24;
        if generation == 0 || remaining == 0 || remaining > bytes_remaining / 5 {
            return Err(invalid("Invalid session catalog header"));
        }
        Ok(Self {
            input,
            generation,
            remaining,
            bytes_remaining,
        })
    }

    fn record(&mut self) -> io::Result<Record> {
        let mut length = [0; 4];
        self.input.read_exact(&mut length).map_err(truncated)?;
        let length = u32::from_le_bytes(length) as usize;
        if !(1..=64 << 10).contains(&length) {
            return Err(invalid("Invalid session record length"));
        }
        if length as u64 + 4 > self.bytes_remaining {
            return Err(truncated(io::ErrorKind::UnexpectedEof.into()));
        }
        self.bytes_remaining -= length as u64 + 4;
        let mut buffer = vec![0; length];
        self.input.read_exact(&mut buffer).map_err(truncated)?;
        records::decode(&buffer).map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                invalid("Invalid session record")
            } else {
                error
            }
        })
    }
}

impl Iterator for Reader {
    type Item = io::Result<Record>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return (std::mem::take(&mut self.bytes_remaining) != 0)
                .then(|| Err(invalid("Trailing session catalog bytes")));
        }
        self.remaining -= 1;
        let record = self.record();
        if record.is_err() {
            self.remaining = 0;
            self.bytes_remaining = 0;
        }
        Some(record)
    }
}

/// How many tabs a session could have.
pub(super) const TABS: usize = 150;

/// The part of the check of a catalog that counts the tabs of each session.
/// Scratches that Recovery keeps aside do not count.
pub(super) fn check_tab_count(path: &Path) -> io::Result<()> {
    let mut ordinary = HashMap::new();
    for row in Reader::open(path)? {
        if let Record::Tab(tab) = row?
            && !tab.kind.is_retained()
        {
            let count = ordinary.entry(tab.session).or_insert(0);
            *count += 1;
            if *count > TABS {
                return Err(invalid("Session has too many ordinary tabs"));
            }
        }
    }
    Ok(())
}

/// What a start does with the catalog, except for what makes a new one or
/// replaces one of ede 0.1.
pub(super) fn upgrade_locked(options: &Options) -> io::Result<()> {
    let path = options.root.join("catalog");
    match read_magic(&path)?.as_ref() {
        Some(b"EDECAT02") => Reader::open(&path)?.try_for_each(|row| row.map(drop)),
        Some(b"EDECAT01") | None => unreachable!("not what this is for"),
        _ => Err(invalid(
            "Unsupported recovery catalog; existing data retained",
        )),
    }
}
