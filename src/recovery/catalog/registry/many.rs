//! Profiles with thousands of tabs, for tests and measurements.

use super::{Image, Placement, Record, Session, Tab};
use crate::recovery::{Id, Options, catalog::TabKind};

/// Add a session called `name` with `tabs` to a profile that no Instance uses.
/// Returns its ID.
pub(crate) fn add_session(
    options: &Options,
    name: &str,
    tabs: impl IntoIterator<Item = TabKind>,
) -> Id {
    let image = Image::read(&options.root.join("catalog")).unwrap();
    let generation = image.generation();
    let mut rows: Vec<_> = image.records().iter().cloned().collect();
    let sessions = image.records().sessions();
    let session = Session {
        id: Id::fresh().unwrap(),
        ordinal: sessions.map(|session| session.ordinal).max().unwrap() + 1,
        created: generation,
        name: Some(name.into()),
        membership: generation,
        focus: None,
        folder: None,
        server: None,
    };
    let id = session.id;
    rows.push(Record::Session(session));
    let tabs = (0..).zip(tabs).map(|(order, kind)| Tab {
        id: Id::fresh().unwrap(),
        session: id,
        order,
        membership: generation,
        placement: Placement::Ungrouped,
        kind,
        view: None,
    });
    rows.extend(tabs.map(Record::Tab));
    let rows = rows.into_iter().map(Ok);
    let written = crate::recovery::catalog::publish(options, generation, rows).unwrap();
    written.confirmed().unwrap();
    id
}

/// The file `n` of a project that need not exist.
pub(crate) fn file(n: usize) -> TabKind {
    TabKind::Named {
        path: format!("/home/user/project/src/a/folder/file_{n}.rs").into(),
        diagnostic: String::new(),
    }
}

/// A scratch whose text nothing reads.
pub(crate) fn scratch(_: usize) -> TabKind {
    TabKind::Scratch {
        content: 1,
        creator: Id::fresh().unwrap(),
        object: Id::fresh().unwrap(),
        len: 0,
        format: Default::default(),
        recovery: false,
        diagnostic: String::new(),
    }
}
