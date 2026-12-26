//! Check a whole catalog file before it is put in place or migrated.

use super::image::Image;
use crate::recovery::{Catalog as LegacyCatalog, Id, PAGE_ENTRIES, invalid};
use std::{collections::HashSet, io, path::Path};

/// Read a catalog file from start to end and check it, without changing it.
/// Returns its generation.
pub(super) fn validate(path: &Path) -> io::Result<u64> {
    Ok(Image::read(path)?.generation())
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

#[cfg(test)]
mod tests {
    use super::{
        super::{
            Group, Placement, Record, Session, Tab, TabKind,
            codec::{write_header, write_record},
            groups::COLORS,
        },
        *,
    };
    use crate::document::Format;

    const GENERATION: u64 = 5;
    const DUPLICATE: &str = "Duplicate session catalog metadata";
    const INVALID: &str = "Invalid session catalog record";
    const REFERENCE: &str = "Session catalog has an invalid reference";

    fn session(id: u128, ordinal: u64) -> Record {
        Record::Session(Session {
            id: Id(id),
            ordinal,
            created: 1,
            name: None,
            membership: 1,
            focus: None,
            folder: None,
            server: None,
        })
    }

    fn tab(id: u128, session: u128, placement: Placement) -> Record {
        Record::Tab(Tab {
            id: Id(id),
            session: Id(session),
            order: id as u64,
            membership: 1,
            placement,
            kind: TabKind::Named {
                path: format!("/{id}").into(),
                diagnostic: String::new(),
            },
            view: None,
        })
    }

    fn group(id: u128, session: u128, name: &str) -> Group {
        Group {
            id: Id(id),
            session: Id(session),
            created: 1,
            name: name.into(),
            color: 0,
            collapsed: false,
        }
    }

    fn in_group(id: u128) -> Placement {
        Placement::Group(Id(id))
    }

    /// Validate a catalog with these records, whatever they contain.
    fn audit(records: impl IntoIterator<Item = Record>) -> Result<u64, String> {
        let records: Vec<_> = records.into_iter().collect();
        let mut bytes = Vec::new();
        write_header(&mut bytes, GENERATION).unwrap();
        bytes[16..24].copy_from_slice(&(records.len() as u64).to_le_bytes());
        for record in records {
            write_record(&mut bytes, record).unwrap();
        }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("catalog");
        let mut file = crate::recovery::private_open(&path, true).unwrap();
        io::Write::write_all(&mut file, &bytes).unwrap();
        validate(&path).map_err(|error| error.to_string())
    }

    /// Two sessions, 1 and 2, followed by `records`.
    fn with_sessions(records: impl IntoIterator<Item = Record>) -> Result<u64, String> {
        audit([session(1, 0), session(2, 1)].into_iter().chain(records))
    }

    /// Enough ungrouped tabs, over several sessions, to put what follows them
    /// in a later batch.
    fn filler() -> Vec<Record> {
        let sessions = (0..4u128).map(|n| session(0x1000 + n, 2 + n as u64));
        let tabs = (0..PAGE_ENTRIES as u128)
            .map(|n| tab(0x2000 + n, 0x1000 + n % 4, Placement::Ungrouped));
        sessions.chain(tabs).collect()
    }

    /// C2: pinned tabs and groups with valid records pass, in any order of
    /// records and however far apart they are, in a session with thousands of
    /// tabs.
    #[test]
    fn a_large_session_with_pins_and_groups_is_accepted() {
        let tabs = (0..2_000).map(|n| {
            let placement = match n % 10 {
                0 => Placement::Pinned,
                n @ 1..=6 => in_group(0x100 + n),
                _ => Placement::Ungrouped,
            };
            tab(0x1_0000 + n, 1, placement)
        });
        let groups = (1..=6).map(|n| Record::Group(group(0x100 + n, 1, &format!("G{n}"))));
        assert_eq!(
            with_sessions(groups.clone().chain(tabs.clone())),
            Ok(GENERATION)
        );
        // Another session can use the same group name.
        let other = [
            Record::Group(group(0x300, 2, "g1")),
            tab(0x301, 2, in_group(0x300)),
        ];
        let apart = tabs.chain(filler()).chain(groups).chain(other);
        assert_eq!(with_sessions(apart), Ok(GENERATION));
    }

    /// C2, invariant 1: a group's ID is nonzero and no session, tab or other
    /// group has it, near or far.
    #[test]
    fn a_group_id_is_unique() {
        let tabs = [tab(3, 1, in_group(4)), tab(5, 1, Placement::Ungrouped)];
        let grouped = |id, name| {
            [
                Record::Group(group(id, 1, name)),
                tab(id + 90, 1, in_group(id)),
            ]
        };
        for (id, taken_by) in [(1, "a session"), (4, "a group"), (5, "a tab")] {
            for far in [false, true] {
                let records = [Record::Group(group(4, 1, "Docs"))]
                    .into_iter()
                    .chain(tabs.clone())
                    .chain(if far { filler() } else { Vec::new() })
                    .chain(grouped(id, "Other"));
                let result = with_sessions(records);
                assert_eq!(result, Err(DUPLICATE.into()), "{taken_by}, far: {far}");
            }
        }
        assert_eq!(
            with_sessions(grouped(0, "Docs")),
            Err("Missing session metadata identity".into())
        );
    }

    /// C2, invariant 2: a group has a session and at least one of its tabs.
    #[test]
    fn a_group_has_a_session_and_a_tab() {
        let docs = || Record::Group(group(4, 1, "Docs"));
        assert_eq!(with_sessions([docs()]), Err(REFERENCE.into()));
        // The group's only tab may be more than a batch away on either side.
        let only = || tab(3, 1, in_group(4));
        let far = |first, last| [first].into_iter().chain(filler()).chain([last]);
        assert_eq!(with_sessions(far(docs(), only())), Ok(GENERATION));
        assert_eq!(with_sessions(far(only(), docs())), Ok(GENERATION));
        // Its tab being in the same missing session does not help.
        let records = [Record::Group(group(4, 9, "Docs")), tab(3, 9, in_group(4))];
        assert_eq!(with_sessions(records), Err(REFERENCE.into()));
    }

    /// C2, invariant 3: a group was created by a generation up to this one.
    #[test]
    fn a_group_is_created_by_a_published_generation() {
        for (created, expected) in [
            (0, Err(INVALID.into())),
            (1, Ok(GENERATION)),
            (GENERATION, Ok(GENERATION)),
            (GENERATION + 1, Err(INVALID.into())),
        ] {
            let group = Group {
                created,
                ..group(4, 1, "Docs")
            };
            let records = [Record::Group(group), tab(3, 1, in_group(4))];
            assert_eq!(with_sessions(records), expected, "{created}");
        }
    }

    /// C2, invariant 4: a grouped tab's group exists in the tab's session,
    /// also when the group has a tab of its own.
    #[test]
    fn a_tab_is_grouped_within_its_session() {
        let missing = [tab(3, 1, in_group(4))];
        assert_eq!(with_sessions(missing), Err(REFERENCE.into()));
        for far in [false, true] {
            let elsewhere = [Record::Group(group(4, 2, "Docs")), tab(5, 2, in_group(4))]
                .into_iter()
                .chain(if far { filler() } else { Vec::new() })
                .chain([tab(3, 1, in_group(4))]);
            assert_eq!(with_sessions(elsewhere), Err(REFERENCE.into()));
        }
    }

    /// C2, invariant 5: a stored name follows the name rules except for its
    /// width, and is unique in the session ignoring case.
    #[test]
    fn a_group_name_is_valid_and_unique() {
        let named =
            |name: &str| with_sessions([Record::Group(group(4, 1, name)), tab(3, 1, in_group(4))]);
        let long = "a".repeat(crate::recovery::catalog::groups::NAME_BYTES);
        assert_eq!(named(&long), Ok(GENERATION), "wider than 24 cells");
        for name in ["", " Docs", "Docs ", "a\nb", "pinned", &format!("{long}a")] {
            assert_eq!(named(name), Err(INVALID.into()), "{name:?}");
        }
        for far in [false, true] {
            let records = [Record::Group(group(4, 1, "Straße")), tab(3, 1, in_group(4))]
                .into_iter()
                .chain(if far { filler() } else { Vec::new() })
                .chain([
                    Record::Group(group(6, 1, "STRASSE")),
                    tab(5, 1, in_group(6)),
                ]);
            assert_eq!(with_sessions(records), Err(DUPLICATE.into()));
        }
    }

    /// C2, invariant 6.
    #[test]
    fn a_group_color_is_in_range() {
        for (color, expected) in [
            (COLORS - 1, Ok(GENERATION)),
            (COLORS, Err(INVALID.to_owned())),
        ] {
            let group = Group {
                color,
                ..group(4, 1, "Docs")
            };
            let records = [Record::Group(group), tab(3, 1, in_group(4))];
            assert_eq!(with_sessions(records), expected);
        }
    }

    /// C2, invariant 7: a scratch that Recovery retains is in no section.
    #[test]
    fn a_retained_scratch_is_not_placed() {
        for (recovery, placement, accepted) in [
            (true, Placement::Ungrouped, true),
            (true, Placement::Pinned, false),
            (true, in_group(4), false),
            (false, Placement::Pinned, true),
            (false, in_group(4), true),
        ] {
            let Record::Tab(tab) = tab(3, 1, placement) else {
                unreachable!()
            };
            let scratch = Tab {
                kind: TabKind::Scratch {
                    content: 1,
                    creator: Id(7),
                    object: Id(8),
                    len: 0,
                    format: Format::default(),
                    recovery,
                    diagnostic: String::new(),
                },
                ..tab
            };
            let records = [
                Record::Group(group(4, 1, "Docs")),
                super::tests::tab(5, 1, in_group(4)),
                Record::Tab(scratch),
            ];
            let expected = if accepted {
                Ok(GENERATION)
            } else {
                Err(INVALID.into())
            };
            assert_eq!(with_sessions(records), expected, "{recovery} {placement:?}");
        }
    }
}
