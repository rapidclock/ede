//! Actions for a tab that has just gone, and the end of the editor's thread.
//!
//! Another window can close a tab while the user answers a question about it in this
//! one, and a key can be on its way as its tab is closed. That is no reason for the
//! editor to end.

use super::{
    placement::tests::{open, options, tab},
    tests::window,
    *,
};
use crate::{
    command::{Command, Movement},
    document::{FaultInjector, IoPoint},
    recovery::catalog::{Placement, registry::PlaceTo},
    test_support::deadline,
};
use std::{
    fs,
    sync::mpsc::{self, Receiver},
    thread,
};

/// All that names a tab, for the tab `id`, and what names a session that is gone.
fn actions(id: TabId, document: DocumentId, folder: &Path) -> Vec<Action> {
    let conflict = NamedConflict {
        tab: id,
        document,
        revision: document::Revision(1),
        warning: 0,
    };
    let for_tab = |action| Action::ForTab(id, Box::new(action));
    let (session, group) = (Id::fresh().unwrap(), Id::fresh().unwrap());
    let mut all = vec![
        Action::Switch(id),
        Action::RemoveTab(id),
        Action::CancelOpen(id),
        Action::RetryRefresh(id),
        Action::InspectLineEnding(id),
        Action::SetLanguage(id, crate::syntax::Choice::Auto),
        Action::RetryHighlighting(id),
        Action::ToggleFollow(id),
        Action::TogglePoll(id),
        Action::RefreshRemote(id),
        Action::RetryFinish(id),
        Action::ExportRetained(id, folder.join("export")),
        Action::SaveRemoteCopy(id, folder.join("remote")),
        Action::SaveCopy(id, folder.join("copy")),
        Action::SaveKeptCopy(id, folder.join("kept")),
        for_tab(Action::Insert("x".into())),
        for_tab(Action::Save(None)),
        for_tab(Action::Save(Some(folder.join("as")))),
        for_tab(Action::Command(Command::Move(Movement::Down, false))),
        Action::OpenSavedVersion(conflict),
        Action::Overwrite(conflict),
        Action::SaveConflictCopy(conflict, folder.join("conflict")),
        Action::KeepSeparateScratch(conflict),
        Action::DiscardScratchEdits(conflict),
        Action::FocusConflictTab(id),
        Action::GuardInSection(id, Placement::Ungrouped, None),
        Action::GuardInSection(id, Placement::Ungrouped, Some(id)),
        Action::SelectSession(session),
        Action::RenameSession(session, None, "name".into()),
        Action::CollapseGroup {
            session,
            id: group,
            collapsed: true,
        },
        Action::Reconnect(session),
        Action::Placement(PlacementRequest::TogglePin(id)),
        Action::Placement(PlacementRequest::Place {
            session,
            tabs: vec![(id, Placement::Ungrouped)],
            to: PlaceTo::Pinned,
            gate: None,
        }),
        Action::MoveTabs(MoveRequest {
            source: (session, 1),
            destination: (group, 1),
            tabs: vec![id],
            group: None,
            gate: Arc::default(),
        }),
        Action::CloseSession(CloseCommand::Survey(session)),
        Action::CloseSession(CloseCommand::Choose(77, CloseChoice::DiscardAll)),
        Action::CloseSession(CloseCommand::Step(77)),
    ];
    for after in [
        After::QuitTab(id),
        After::Close(id),
        After::CloseSession(id),
    ] {
        all.extend([
            Action::Guard(after),
            Action::Discard(after, None),
            Action::SaveGuard(after, None),
            Action::SaveGuard(after, Some(folder.join("guard"))),
            Action::SaveAllGuard(after),
            Action::KeepEdits(after),
            Action::KeepAllEdits(after),
            Action::DiscardKept(after),
        ]);
    }
    all
}

/// Each of them has nothing left to work on. Where the user is waiting for something, the
/// window says so in words that fit a tab.
#[test]
fn nothing_that_names_a_tab_that_is_gone_ends_the_editor() {
    for is_scratch in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut local = window(&options(&root));
        let (events, inbox) = mpsc::sync_channel(4096);
        local.events = events;
        open(&mut local, &root, "ab");
        let mut gone = tab(&local, "a");
        let document = local.tab.screen.document.unwrap();
        if is_scratch {
            local.action(Action::New).unwrap();
            gone = local.tab.screen.tab.unwrap();
            local.action(Action::Insert("edit".into())).unwrap();
        }
        local.action(Action::RemoveTab(gone)).unwrap();
        for action in actions(gone, document, root.path()) {
            let what = format!("{is_scratch}: {action:?}")
                .chars()
                .take(200)
                .collect::<String>();
            inbox.try_iter().for_each(drop);
            let result = local.action(action);
            assert!(!matches!(result, Err(Error::Closed)), "{what}");
            for _ in 0..3 {
                assert!(local.poll_background(), "{what}");
            }
            let closed = Error::Closed.to_string();
            let told = inbox.try_iter().map(|event| format!("{event:?}"));
            let told: Vec<_> = told.filter(|told| told.contains(&closed)).collect();
            assert!(told.is_empty(), "{what}: {told:?}");
        }
    }
}

/// Panics in a thread of the storage when a file is opened.
#[derive(Debug)]
struct Panics;

impl FaultInjector for Panics {
    fn check(&self, point: IoPoint) -> std::io::Result<()> {
        assert_ne!(point, IoPoint::Read, "planted");
        Ok(())
    }
}

/// An editor with its own thread, on a new profile below `root`.
fn editor(root: &Path, faults: Option<Arc<dyn FaultInjector>>) -> Editor {
    Editor::with_options(
        root.into(),
        crate::stream::Startup::default(),
        crate::recovery::Startup::Profile(options_at(root)),
        None,
        None,
        OpenOptions {
            faults,
            ..OpenOptions::default()
        },
        WorkingFolder::default(),
    )
    .unwrap()
}

fn options_at(root: &Path) -> crate::recovery::Options {
    crate::recovery::Options {
        root: root.join("state"),
        ..Default::default()
    }
}

#[track_caller]
fn wait(what: &str, mut is_done: impl FnMut() -> bool) {
    let until = deadline();
    while !is_done() {
        assert!(Instant::now() < until, "{what}");
        thread::sleep(Duration::from_millis(1));
    }
}

fn hears(events: &Receiver<Event>, text: &str) -> bool {
    events
        .try_iter()
        .any(|event| format!("{event:?}").contains(text))
}

/// The same for the thread itself: the next key still has its effect.
#[test]
fn the_editor_goes_on_after_an_action_for_a_tab_that_is_gone() {
    let root = tempfile::tempdir().unwrap();
    let mut editor = editor(root.path(), None);
    let copy = root.path().join("copy");
    assert!(editor.submit(Action::SaveCopy(TabId(99), copy)));
    wait("nothing was said", || {
        hears(&editor.events, "has been closed, so nothing was saved")
    });
    assert!(editor.submit(Action::New));
    assert!(editor.submit(Action::Insert("still here".into())));
    let acknowledged = editor.sequence;
    wait("no key has an effect", || {
        editor
            .screen()
            .is_some_and(|screen| screen.acknowledged >= acknowledged && screen.modified)
    });
    assert!(!editor.failed());
}

/// A thread that ends by itself is noticed, so that ede gives the terminal back and says
/// so. One that could not start has said why.
#[test]
fn an_editor_that_ends_by_itself_is_noticed() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("a.txt");
    fs::write(&path, "a\n").unwrap();
    let mut editor = editor(root.path(), Some(Arc::new(Panics)));
    assert!(!editor.failed());
    assert!(editor.submit(Action::Open(path)));
    wait("the end is not noticed", || {
        editor.events.try_iter().for_each(drop);
        editor.failed()
    });

    // A file is in the place of its folder.
    let other = tempfile::tempdir().unwrap();
    fs::write(other.path().join("state"), "").unwrap();
    let editor = self::editor(other.path(), None);
    let is_finished = || editor.worker.as_ref().unwrap().is_finished();
    wait("it goes on", is_finished);
    assert!(!editor.failed());
    let said = editor
        .events
        .try_iter()
        .any(|event| matches!(event, Event::ProfileUnavailable(_)));
    assert!(said);
}
