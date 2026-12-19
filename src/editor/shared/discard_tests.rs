//! Tests for resolving a shared-scratch conflict with Discard: the
//! dialog's Discard, a stale Discard, and Discard when closing the tab.

use super::*;
use std::{sync::mpsc::Receiver, thread};

/// Run `local`, with its checkpoints due at once, until `done` holds.
fn pump(local: &mut Coordinator, mut done: impl FnMut(&mut Coordinator) -> bool) {
    let deadline = crate::test_support::deadline();
    while !done(local) {
        assert!(Instant::now() < deadline, "the window did not settle");
        if let Some(shared) = local.shared.as_mut() {
            shared.checkpoint_due = Instant::now();
        }
        local.poll_background();
        thread::sleep(Duration::from_millis(5));
    }
}

/// Whether `tab` in `local` is attached and `test` holds for it.
fn attached(local: &Coordinator, tab: TabId, test: impl Fn(&AttachedTab) -> bool) -> bool {
    local
        .tabs
        .iter()
        .any(|entry| entry.id == tab && entry.shared.as_ref().is_some_and(&test))
}

/// Two windows on `default` edit the same checkpointed scratch; A's
/// checkpoint wins and B reports a conflict. Returns B, its inbox, its
/// tab and the conflict, with the profile directory kept alive.
fn scratch_conflict() -> (
    tempfile::TempDir,
    crate::recovery::Options,
    Coordinator,
    Receiver<Event>,
    TabId,
    NamedConflict,
) {
    use super::closing::tests::{profile, window};
    let root = tempfile::tempdir().unwrap();
    let options = profile(&root);
    let (mut a, _a_events) = window(&options, false);
    a.action(Action::New).unwrap();
    a.action(Action::Insert("base".into())).unwrap();
    let a_tab = a.tab.screen.tab.unwrap();
    pump(&mut a, |a| attached(a, a_tab, |tab| !tab.claim));
    let (mut b, b_events) = window(&options, false);
    pump(&mut b, |b| {
        b.tab.screen.document.is_some()
            && !b.tab.screen.loading
            && crate::editor::tests::contents(b) == "base"
    });
    let later = Instant::now() + Duration::from_secs(3600);
    a.shared.as_mut().unwrap().checkpoint_due = later;
    b.shared.as_mut().unwrap().checkpoint_due = later;
    a.action(Action::Insert("-a".into())).unwrap();
    b.action(Action::Insert("-b".into())).unwrap();
    pump(&mut a, |a| attached(a, a_tab, |tab| !tab.claim));
    let b_tab = b.tab.screen.tab.unwrap();
    pump(&mut b, |b| attached(b, b_tab, |tab| tab.conflicted));
    let conflict = b_events
        .try_iter()
        .find_map(|event| match event {
            Event::ScratchConflict(conflict, _) => Some(conflict),
            _ => None,
        })
        .expect("a scratch conflict event");
    drop(a);
    (root, options, b, b_events, b_tab, conflict)
}

/// F5: Discard in the scratch conflict dialog drops this window's edits
/// and shows the winning checkpoint; the tab is no longer conflicted
/// or claimed, and a new window sees one scratch with the winner.
#[test]
fn discard_scratch_edits_shows_the_winner() {
    let (_root, options, mut b, _events, tab, conflict) = scratch_conflict();
    b.action(Action::DiscardScratchEdits(conflict)).unwrap();
    pump(&mut b, |b| {
        !b.tab.screen.loading && crate::editor::tests::contents(b) == "base-a"
    });
    assert!(attached(&b, tab, |tab| !tab.conflicted && !tab.claim));
    assert!(!b.tab.screen.modified);
    let (mut c, _) = super::closing::tests::window(&options, false);
    pump(&mut c, |c| {
        c.tab.screen.document.is_some() && !c.tab.screen.loading
    });
    assert_eq!(crate::editor::tests::contents(&mut c), "base-a");
    let scratches = c
        .tabs
        .iter()
        .filter(|tab| {
            tab.shared
                .as_ref()
                .is_some_and(|shared| shared.is_scratch())
        })
        .count();
    assert_eq!(scratches, 1);
}

/// F5: a Discard for a conflict the tab has moved past (an edit after
/// the dialog opened) is refused, and the edits stay.
#[test]
fn a_stale_scratch_discard_keeps_the_edits() {
    let (_root, _options, mut b, _events, tab, conflict) = scratch_conflict();
    b.action(Action::Insert("x".into())).unwrap();
    assert!(matches!(
        b.action(Action::DiscardScratchEdits(conflict)),
        Err(Error::StaleRevision)
    ));
    assert_eq!(crate::editor::tests::contents(&mut b), "base-bx");
    assert!(attached(&b, tab, |tab| tab.conflicted));
}

/// F5: closing a conflicted shared scratch with Discard resolves the
/// conflict (the winner is shown) instead of closing the tab.
#[test]
fn discard_on_close_of_a_conflicted_scratch_resolves_it() {
    let (_root, _options, mut b, events, tab, _conflict) = scratch_conflict();
    b.action(Action::Discard(After::Close(tab), None)).unwrap();
    let deadline = crate::test_support::deadline();
    loop {
        if events
            .try_iter()
            .any(|event| matches!(event, Event::GuardSaveStopped(_)))
        {
            break;
        }
        assert!(Instant::now() < deadline, "the close was not stopped");
        b.poll_background();
        thread::sleep(Duration::from_millis(5));
    }
    assert!(b.tabs.iter().any(|entry| entry.id == tab), "the tab stays");
    pump(&mut b, |b| {
        !b.tab.screen.loading && crate::editor::tests::contents(b) == "base-a"
    });
    assert!(attached(&b, tab, |tab| !tab.conflicted));
}
