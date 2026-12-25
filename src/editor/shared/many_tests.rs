//! Sessions with thousands of tabs.

use super::{
    closing::tests::{closed, profile, sessions, survey, window},
    movement::MoveRequest,
    placement::{PlacementRequest, tests::group},
    *,
};
use crate::{
    editor::session::Rest,
    recovery::catalog::registry::{PlaceTo, many},
};

/// Run `act`, and tell how long it took when the tests are asked to print.
fn timed<T>(what: &str, act: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let value = act();
    println!("{what}: {:?}", start.elapsed());
    value
}

/// A profile with a session of `count` tabs called `Work` beside the default
/// one, which no window uses.
fn with_tabs(
    root: &tempfile::TempDir,
    count: usize,
    kind: impl Fn(usize) -> TabKind,
) -> (Options, Id) {
    let options = profile(root);
    let (local, _) = window(&options, false);
    finish(local);
    let session = many::add_session(&options, "Work", (0..count).map(kind));
    (options, session)
}

fn finish(local: Coordinator) {
    local.shared.unwrap().shutdown();
}

/// The labels of the tabs in the session on screen, with what they are in.
fn listed(local: &mut Coordinator) -> Vec<(TabId, Arc<str>, Placement)> {
    local.summarize();
    let tabs = local.tab.screen.tabs.iter();
    tabs.map(|tab| (tab.id, tab.label.clone(), tab.placement))
        .collect()
}

fn move_to(local: &mut Coordinator, to: Id, tabs: &[TabId], group: Option<Id>) {
    let from = local.session_scope().unwrap();
    let all = sessions(local);
    let membership = |id| all.iter().find(|row| row.id == id).unwrap().membership;
    let request = MoveRequest {
        source: (from, membership(from)),
        destination: (to, membership(to)),
        tabs: tabs.to_vec(),
        group,
        gate: Arc::default(),
    };
    local.move_tabs(&request).unwrap();
}

/// Stage 04, C7: 1,500 tabs move to another session in one action, and back.
/// They keep their order there, a group moves with its tabs, and what stays
/// behind keeps its pins and groups.
#[test]
fn many_tabs_are_moved_and_moved_back() {
    let root = tempfile::tempdir().unwrap();
    let file = |n: usize| {
        let path = root.path().join(format!("file_{n}"));
        std::fs::write(&path, "text").unwrap();
        TabKind::Named {
            path,
            diagnostic: String::new(),
        }
    };
    let (options, work) = with_tabs(&root, 1_600, file);
    let (mut local, _inbox) = window(&options, false);
    let home = local.session_scope().unwrap();
    timed("attach", || {
        local.action(Action::SelectSession(work)).unwrap();
    });
    let before = listed(&mut local);
    assert_eq!(before.len(), 1_600);

    let ids = |tabs: &[(TabId, Arc<str>, Placement)]| -> Vec<TabId> {
        tabs.iter().map(|(id, ..)| *id).collect()
    };
    let place = |local: &mut Coordinator, tabs: &[TabId], to: PlaceTo| {
        let request = PlacementRequest::Place {
            session: work,
            tabs: tabs.iter().map(|id| (*id, Placement::Ungrouped)).collect(),
            to,
            gate: None,
        };
        local.action(Action::Placement(request)).unwrap();
    };
    let docs = PlaceTo::NewGroup {
        name: "Docs".into(),
        color: 0,
    };
    timed("pin and group", || {
        place(&mut local, &ids(&before[..20]), PlaceTo::Pinned);
        place(&mut local, &ids(&before[20..100]), docs);
    });
    let docs = group(&mut local, "Docs");
    assert_eq!(docs.tabs, 80);

    let moving = &before[100..];
    timed("move", || move_to(&mut local, home, &ids(moving), None));
    let stayed = listed(&mut local);
    assert_eq!(ids(&stayed), ids(&before[..100]));
    let kept =
        |tabs: &[(TabId, Arc<str>, Placement)], place| tabs.iter().all(|(_, _, at)| *at == place);
    assert!(kept(&stayed[..20], Placement::Pinned));
    assert!(kept(&stayed[20..], Placement::Group(docs.id)));
    timed("move the group", || {
        move_to(&mut local, home, &ids(&stayed[20..]), Some(docs.id));
    });

    local.action(Action::SelectSession(home)).unwrap();
    let there = listed(&mut local);
    let arrived = there
        .iter()
        .filter(|(_, _, at)| *at == Placement::Ungrouped);
    let arrived: Vec<_> = arrived.map(|(id, ..)| *id).collect();
    assert_eq!(arrived, ids(moving));
    let docs = group(&mut local, "Docs");
    assert_eq!(docs.tabs, 80);
    timed("move back", || move_to(&mut local, work, &arrived, None));
    local.action(Action::SelectSession(work)).unwrap();
    let back = listed(&mut local);
    assert_eq!(ids(&back[20..]), ids(moving));
    assert!(kept(&back[..20], Placement::Pinned));
    assert!(kept(&back[20..], Placement::Ungrouped));
    timed("poll", || local.poll_background());
    finish(local);
}

/// Stage 04, C5, C7: a session with thousands of tabs is closed, and Move All
/// takes thousands of scratches to another one in their order.
#[test]
fn a_session_with_thousands_of_tabs_is_closed() {
    for (kind, moves) in [(many::file as fn(usize) -> _, false), (many::scratch, true)] {
        let root = tempfile::tempdir().unwrap();
        let (options, work) = with_tabs(&root, 5_000, kind);
        let (mut local, inbox) = window(&options, false);
        let home = sessions(&local)[0].clone();
        timed("attach", || {
            local.action(Action::SelectSession(work)).unwrap();
        });
        let before = listed(&mut local);
        assert_eq!(before.len(), 5_000);
        let resting = local.tabs.iter().filter(|tab| {
            let state = local.state_of(tab);
            state.is_some_and(|state| state.rest != Rest::Awake)
        });
        assert_eq!(resting.count(), 4_999);
        timed("close", || {
            let plan = survey(&mut local, &inbox, work).plan;
            let choice = if moves {
                CloseChoice::MoveAll(home.id, home.membership)
            } else {
                CloseChoice::Close
            };
            local.close_command(CloseCommand::Choose(plan, choice));
            closed(&mut local, &inbox).unwrap();
        });
        assert_eq!(local.session_scope(), Some(home.id));
        let after = listed(&mut local);
        let arrived = after.iter().map(|(_, label, _)| label);
        let expected: Vec<_> = before.iter().filter(|_| moves).collect();
        assert!(arrived.eq(expected.iter().map(|(_, label, _)| label)));
        assert_eq!(sessions(&local).len(), 1);
        finish(local);
    }
}
