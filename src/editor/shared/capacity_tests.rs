//! Tests for a window that visits several sessions holding the most tabs.

use super::*;
use crate::{
    TAB_LIMIT,
    recovery::catalog::registry::{NewTab, Registry},
};
use std::thread;

/// Run `local` until every tab of its session has loaded.
fn load(local: &mut Coordinator) {
    let deadline = crate::test_support::deadline();
    let loaded = |local: &Coordinator| {
        local.opening.is_none()
            && local.tabs.iter().all(|tab| {
                local
                    .state(tab.id)
                    .is_some_and(|state| state.info.is_some())
            })
    };
    while !loaded(local) {
        assert!(Instant::now() < deadline, "the tabs did not load");
        local.poll_background();
        thread::sleep(Duration::from_millis(1));
    }
}

/// C9, C11: a window visits three full sessions and returns to the first.
/// Every attach succeeds, tabs of each session load and edit, one full
/// session leaves document work at least 24 MiB of the default buffer pool
/// and three leave at least 8 MiB. A session that no longer fits the tab
/// allowance is refused whole, with the current session intact.
#[test]
fn a_window_visits_three_full_sessions_and_refuses_a_fourth() {
    use super::closing::tests::{profile, window};
    let root = tempfile::tempdir().unwrap();
    let options = profile(&root);
    let mut peer = Registry::open(options.clone()).unwrap();
    let mut sessions = Vec::new();
    // The allowance has room for 62 tabs after three full sessions.
    for (name, tabs) in [
        ("One", TAB_LIMIT),
        ("Two", TAB_LIMIT),
        ("Three", TAB_LIMIT),
        ("Four", 63),
    ] {
        let generation = transact(
            &mut peer,
            Change::Create {
                name: name.into(),
                folder: None,
            },
        )
        .unwrap();
        let session = peer.created_at(generation).unwrap();
        for n in 0..tabs {
            let path = root.path().join(format!("{name}-{n}"));
            std::fs::write(&path, name).unwrap();
            let id = Id::fresh().unwrap();
            let kind = NewTab::Named(path);
            transact_tab(&mut peer, TabChange::Add { session, id, kind }).unwrap();
        }
        sessions.push(session);
    }

    let (mut local, _events) = window(&options, false);
    local.start_file_monitor().unwrap();
    // The fixture's own tab belongs to no session.
    let unscoped = local.tabs[0].id;
    local.remove_tab(unscoped).unwrap();
    for (index, spare) in [(0, 24 << 20), (1, 0), (2, 8 << 20)] {
        local.attach_session(Some(sessions[index])).unwrap();
        load(&mut local);
        assert_eq!(local.tabs.len(), (index + 1) * TAB_LIMIT);
        local.action(Action::Insert("edited ".into())).unwrap();
        let text = crate::editor::tests::contents(&mut local);
        assert_eq!(text, format!("edited {}", ["One", "Two", "Three"][index]));
        let (buffers, _) = local.service.headroom();
        assert!(buffers >= spare, "{} sessions leave {buffers}", index + 1);
    }
    let shown = local.tab.screen.tab;
    let before = local.service.headroom();
    let error = local.attach_session(Some(sessions[3])).unwrap_err();
    assert!(
        matches!(error, Error::ResourceLimit("aggregate buffer budget")),
        "{error}"
    );
    assert_eq!(local.session_scope(), Some(sessions[2]));
    assert_eq!(local.tab.screen.tab, shown);
    assert_eq!(local.tabs.len(), 3 * TAB_LIMIT);
    assert_eq!(local.service.headroom(), before);
    local.attach_session(Some(sessions[0])).unwrap();
    assert_eq!(crate::editor::tests::contents(&mut local), "edited One");
    assert_eq!(local.tabs.len(), 3 * TAB_LIMIT);
}
