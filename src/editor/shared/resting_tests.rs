//! Tabs that sleep or are not loaded yet, in windows that share a profile.

use super::{
    movement::MoveRequest,
    placement::tests::{group, new_group, open, options, pin, quit, shown, tab},
    tests::{settle, window},
    *,
};
use crate::{
    command::{Command, Movement},
    editor::{
        session::Rest,
        tests::{contents, saved},
    },
};
use std::fs;

fn rest(local: &Coordinator, id: TabId) -> Rest {
    local.state(id).unwrap().rest
}

fn label(local: &Coordinator, id: TabId) -> String {
    let mut tabs = local.tabs.iter();
    tabs.find(|tab| tab.id == id).unwrap().label.to_string()
}

/// Show `label` and have every other tab that is awake go to sleep.
fn leave_only(local: &mut Coordinator, label: &str) {
    local.switch_tab(tab(local, label)).unwrap();
    let limit = std::mem::replace(&mut local.awake_limit, 1);
    if let Some(shared) = &mut local.shared {
        shared.checkpoint_due = Instant::now();
    }
    settle(local, |local| local.awake.len() == 1);
    local.awake_limit = limit;
}

/// Move the tabs `labels` of the session on screen to the session `to`.
fn move_to(local: &mut Coordinator, to: Id, labels: &[&str]) -> Result<(), Error> {
    let tabs = labels.iter().map(|label| tab(local, label)).collect();
    let from = local.session_scope().unwrap();
    let registry = &local.shared.as_ref().unwrap().profile;
    let sessions = registry.call(|registry| registry.page(None)).unwrap();
    let membership = |id| {
        let mut sessions = sessions.iter();
        sessions
            .find(|session| session.id == id)
            .unwrap()
            .membership
    };
    local.move_tabs(&MoveRequest {
        source: (from, membership(from)),
        destination: (to, membership(to)),
        tabs,
        group: None,
        gate: Arc::default(),
    })
}

/// Show the session `to`.
fn select(local: &mut Coordinator, to: Id) {
    local.action(Action::SelectSession(to)).unwrap();
}

/// A window with a session `Other` beside the one on screen.
fn two_sessions(root: &tempfile::TempDir) -> (Coordinator, Id, Id) {
    let mut local = window(&options(root));
    let home = local.session_scope().unwrap();
    local.action(Action::NewSession("Other".into())).unwrap();
    let other = local.session_scope().unwrap();
    select(&mut local, home);
    (local, home, other)
}

/// C9, C16: what the tab lists do with a tab needs no text, so a tab that
/// sleeps stays asleep through all of it, also in another session, and has its
/// unsaved edits, its undo steps and its caret afterwards.
#[test]
fn a_sleeping_tab_is_pinned_grouped_moved_and_closed() {
    let root = tempfile::tempdir().unwrap();
    let (mut local, home, other) = two_sessions(&root);
    open(&mut local, &root, "abcd");
    local.switch_tab(tab(&local, "b")).unwrap();
    local.action(Action::Insert("kept ".into())).unwrap();
    local.action(Action::New).unwrap();
    local.action(Action::Insert("note".into())).unwrap();
    let scratch = local.tab.screen.tab.unwrap();
    let name = label(&local, scratch);
    let ids = ["a", "b", "c", name.as_str()].map(|label| tab(&local, label));
    leave_only(&mut local, "d");
    let asleep = |local: &Coordinator, what: &str| {
        for id in ids {
            assert_eq!(rest(local, id), Rest::Asleep, "{what}");
        }
    };
    asleep(&local, "left alone");

    pin(&mut local, "a");
    new_group(&mut local, "c", "Docs");
    assert_eq!(shown(&mut local), format!("*a Docs:c b d {name}"));
    assert_eq!(group(&mut local, "Docs").tabs, 1);
    asleep(&local, "pinned and in a group");

    move_to(&mut local, other, &["b", &name]).unwrap();
    assert_eq!(shown(&mut local), "*a Docs:c d");
    asleep(&local, "moved");
    select(&mut local, other);
    // A scratch is numbered anew where it arrives.
    let name = label(&local, scratch);
    let b = tab(&local, "b");
    assert_eq!((b, tab(&local, &name)), (ids[1], ids[3]));
    local.switch_tab(b).unwrap();
    assert_eq!(rest(&local, ids[3]), Rest::Asleep);
    assert_eq!(contents(&mut local), "kept b\n");
    assert_eq!(local.tab.screen.position.caret, 5);
    assert!(local.tab.screen.modified);
    leave_only(&mut local, &name);
    assert_eq!(contents(&mut local), "note");
    move_to(&mut local, home, &["b"]).unwrap();
    assert_eq!(rest(&local, b), Rest::Asleep, "moved back");
    select(&mut local, home);
    local.switch_tab(b).unwrap();
    local.action(Action::Command(Command::Undo)).unwrap();
    assert_eq!(contents(&mut local), "b\n");

    leave_only(&mut local, "d");
    let document = local.state(ids[2]).unwrap().screen.document.unwrap();
    assert!(local.call(Request::Info(document)).is_ok());
    local.action(Action::RemoveTab(ids[2])).unwrap();
    assert!(local.state(ids[2]).is_none(), "it is closed");
    assert_eq!(rest(&local, ids[0]), Rest::Asleep);
    let gone = local.call(Request::Info(document));
    assert!(matches!(gone, Err(Error::Closed)), "its document is closed");
}

/// C9: the same holds for a tab that was not loaded.
#[test]
fn a_tab_that_is_not_loaded_is_pinned_grouped_moved_and_closed() {
    let root = tempfile::tempdir().unwrap();
    let (mut local, home, other) = two_sessions(&root);
    open(&mut local, &root, "abcd");
    quit(local);
    let mut local = window(&options(&root));
    assert_eq!(local.session_scope(), Some(home));
    let ids = ["a", "b", "c"].map(|label| tab(&local, label));
    let not_loaded = |local: &Coordinator, what: &str| {
        for id in ids {
            assert_eq!(rest(local, id), Rest::NotLoaded, "{what}");
        }
    };
    not_loaded(&local, "after a start");
    pin(&mut local, "a");
    new_group(&mut local, "c", "Docs");
    assert_eq!(shown(&mut local), "*a Docs:c b d");
    not_loaded(&local, "pinned and in a group");
    move_to(&mut local, other, &["b"]).unwrap();
    not_loaded(&local, "moved");
    select(&mut local, other);
    assert_eq!(tab(&local, "b"), ids[1]);
    settle(&mut local, |local| !local.tab.screen.loading);
    assert_eq!(contents(&mut local), "b\n");
    select(&mut local, home);
    local.action(Action::RemoveTab(ids[2])).unwrap();
    assert!(local.state(ids[2]).is_none(), "it is closed");
    assert_eq!(rest(&local, ids[0]), Rest::NotLoaded);
}

/// C9: a tab whose folder is renamed while it sleeps follows its file, and Save
/// writes its edits there.
#[test]
fn a_sleeping_tab_follows_a_renamed_folder() {
    let root = tempfile::tempdir().unwrap();
    let mut local = window(&options(&root));
    let docs = root.path().join("docs");
    fs::create_dir(&docs).unwrap();
    for name in ["edited", "clean"] {
        fs::write(docs.join(name), name).unwrap();
        local.open_and_switch(&docs.join(name)).unwrap();
    }
    let edited = tab(&local, "edited");
    local.switch_tab(edited).unwrap();
    local.action(Action::Insert("mine ".into())).unwrap();
    open(&mut local, &root, "z");
    leave_only(&mut local, "z");
    let clean = tab(&local, "clean");
    let notes = local
        .rename_entry(&docs, std::ffi::OsStr::new("notes"))
        .unwrap();
    for (id, name) in [(edited, "edited"), (clean, "clean")] {
        assert_eq!(rest(&local, id), Rest::Asleep);
        let path = local.state(id).unwrap().screen.path.clone();
        assert_eq!(path, Some(notes.join(name)));
    }
    local.queue_save(edited, None).unwrap();
    saved(&mut local);
    local.switch_tab(edited).unwrap();
    assert!(!local.tab.screen.modified, "{}", local.tab.screen.message);
    assert_eq!(
        fs::read_to_string(notes.join("edited")).unwrap(),
        "mine edited"
    );
    assert!(!docs.exists());
    local.switch_tab(clean).unwrap();
    assert_eq!(contents(&mut local), "clean");
}

/// C12: a scratch that sleeps here and is changed in another window stays
/// asleep. Shown again it has the new text, and Undo goes back to the text it
/// had, and further.
#[test]
fn a_sleeping_scratch_takes_over_what_another_window_wrote() {
    let root = tempfile::tempdir().unwrap();
    let options = options(&root);
    let mut here = window(&options);
    here.action(Action::New).unwrap();
    here.action(Action::Insert("a long first line".into()))
        .unwrap();
    here.action(Action::Insert(" and more".into())).unwrap();
    let scratch = here.tab.screen.tab.unwrap();
    open(&mut here, &root, "z");
    leave_only(&mut here, "z");
    assert_eq!(rest(&here, scratch), Rest::Asleep);
    let document = here.state(scratch).unwrap().screen.document;
    let room = here.service.headroom();

    let mut there = window(&options);
    let same = tab(&there, &label(&here, scratch));
    there.switch_tab(same).unwrap();
    settle(&mut there, |there| !there.tab.screen.loading);
    assert_eq!(contents(&mut there), "a long first line and more");
    there.action(Action::Command(Command::SelectAll)).unwrap();
    there.action(Action::Insert("short".into())).unwrap();
    there.shared.as_mut().unwrap().checkpoint_due = Instant::now();
    settle(&mut there, |there| !there.awaits_checkpoint(same));

    settle(&mut here, |here| here.awaits_refresh(scratch));
    for _ in 0..20 {
        here.poll_background();
    }
    assert_eq!(rest(&here, scratch), Rest::Asleep, "the change woke it");
    let state = here.state(scratch).unwrap();
    assert_eq!(state.screen.document, document);
    assert_eq!(here.service.headroom(), room, "something was loaded");

    here.switch_tab(scratch).unwrap();
    settle(&mut here, |here| here.tab.info.as_ref().unwrap().len == 5);
    assert_eq!(contents(&mut here), "short");
    assert!(here.tab.screen.position.caret <= 5);
    for expected in ["a long first line and more", "a long first line", ""] {
        here.action(Action::Command(Command::Undo)).unwrap();
        assert_eq!(contents(&mut here), expected);
    }
}

/// C12: closing a sleeping scratch that another window has changed asks about
/// it and leaves it asleep. Saving it then writes the newer text.
#[test]
fn closing_a_sleeping_scratch_saves_what_another_window_wrote() {
    let root = tempfile::tempdir().unwrap();
    let options = options(&root);
    let mut here = window(&options);
    here.action(Action::New).unwrap();
    here.action(Action::Insert("mine".into())).unwrap();
    let scratch = here.tab.screen.tab.unwrap();
    open(&mut here, &root, "z");
    leave_only(&mut here, "z");

    let mut there = window(&options);
    let same = tab(&there, &label(&here, scratch));
    there.switch_tab(same).unwrap();
    settle(&mut there, |there| !there.tab.screen.loading);
    there.action(Action::Insert("theirs, ".into())).unwrap();
    there.shared.as_mut().unwrap().checkpoint_due = Instant::now();
    settle(&mut there, |there| !there.awaits_checkpoint(same));
    settle(&mut here, |here| here.awaits_refresh(scratch));

    let (events, inbox) = std::sync::mpsc::sync_channel(64);
    here.events = events;
    let after = After::Close(scratch);
    here.action(Action::Guard(after)).unwrap();
    let asked = |event| matches!(event, Event::Guard(_, at, true) if at == after);
    assert!(inbox.try_iter().any(asked));
    assert_eq!(rest(&here, scratch), Rest::Asleep, "the question woke it");
    let path = root.path().join("saved");
    here.action(Action::SaveGuard(after, Some(path.clone())))
        .unwrap();
    settle(&mut here, |_| path.exists());
    let text = fs::read_to_string(&path).unwrap();
    assert!(["theirs, mine", "minetheirs, "].contains(&&*text), "{text}");
}

/// C12: a file that another window saves while its tab sleeps here is read
/// again as the tab wakes.
#[test]
fn a_sleeping_tab_takes_over_what_another_window_saved() {
    let root = tempfile::tempdir().unwrap();
    let options = options(&root);
    let mut here = window(&options);
    here.start_file_monitor().unwrap();
    open(&mut here, &root, "ab");
    leave_only(&mut here, "b");
    let a = tab(&here, "a");
    let mut there = window(&options);
    there.switch_tab(tab(&there, "a")).unwrap();
    settle(&mut there, |there| !there.tab.screen.loading);
    there.action(Action::Insert("theirs ".into())).unwrap();
    there.action(Action::Save(None)).unwrap();
    saved(&mut there);
    assert_eq!(rest(&here, a), Rest::Asleep);
    here.switch_tab(a).unwrap();
    settle(&mut here, |here| here.tab.info.as_ref().unwrap().len == 9);
    assert_eq!(contents(&mut here), "theirs a\n");
    here.action(Action::Command(Command::Undo)).unwrap();
    assert_eq!(contents(&mut here), "a\n");
}

/// C12: a tab whose last save met a conflict or failed is not moved to another
/// session, asleep or not.
#[test]
fn a_sleeping_tab_with_an_error_is_not_moved() {
    for conflict in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let (mut local, _, other) = two_sessions(&root);
        open(&mut local, &root, "ab");
        local.switch_tab(tab(&local, "a")).unwrap();
        local.action(Action::Insert("mine ".into())).unwrap();
        let path = root.path().join("a");
        if conflict {
            fs::write(&path, "theirs").unwrap();
        } else {
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap();
        }
        local.action(Action::Save(None)).unwrap();
        saved(&mut local);
        leave_only(&mut local, "b");
        let a = tab(&local, "a");
        assert_eq!(rest(&local, a), Rest::Asleep);
        let error = move_to(&mut local, other, &["a"]).unwrap_err().to_string();
        assert_eq!(error, "Resolve tab errors before moving");
        assert_eq!(rest(&local, a), Rest::Asleep);
        assert_eq!(shown(&mut local), "a b");
    }
}

/// A resting tab reserves what its path needs, also after a rename has given it
/// a longer or a shorter one.
#[test]
fn a_renamed_resting_tab_reserves_what_its_path_needs() {
    let root = tempfile::tempdir().unwrap();
    let mut local = window(&options(&root));
    open(&mut local, &root, "ab");
    leave_only(&mut local, "b");
    let a = tab(&local, "a");
    for name in ["a much longer name than the one before", "c"] {
        let path = local.state(a).unwrap().screen.path.clone().unwrap();
        let renamed = local.rename_entry(&path, std::ffi::OsStr::new(name));
        let expected = Coordinator::idle_charge(Some(&renamed.unwrap()));
        assert_eq!(rest(&local, a), Rest::Asleep);
        assert_eq!(local.tab_charge(a), expected);
    }
}

/// The same when another window renames the file, for a tab that is not loaded
/// here and for one that sleeps.
#[test]
fn a_tab_renamed_in_another_window_reserves_what_its_path_needs() {
    let root = tempfile::tempdir().unwrap();
    let options = options(&root);
    let mut here = window(&options);
    open(&mut here, &root, "abc");
    leave_only(&mut here, "c");
    let mut there = window(&options);
    let path = |local: &Coordinator, id| local.state(id).unwrap().screen.path.clone().unwrap();
    for (local, name) in [(&here, "a"), (&there, "b")] {
        let state = [Rest::Asleep, Rest::NotLoaded][usize::from(name == "b")];
        assert_eq!(rest(local, tab(local, name)), state);
    }
    let long = "a much longer name than the one before";
    let rename = |from: &mut Coordinator, to: &mut Coordinator, name: &str| {
        let id = tab(to, name);
        let before = path(to, id);
        let renamed = from.rename_entry(&before, format!("{long} {name}").as_ref());
        let renamed = renamed.unwrap();
        settle(to, |to| path(to, id) == renamed);
        let expected = Coordinator::idle_charge(Some(&renamed));
        assert_ne!(rest(to, id), Rest::Awake);
        assert_eq!(to.tab_charge(id), expected);
    };
    rename(&mut there, &mut here, "a");
    rename(&mut here, &mut there, "b");
}

/// C9, C12: a sleeping scratch that another window has changed is moved like
/// any other tab, and has the newer text when it is shown there.
#[test]
fn a_moved_scratch_takes_over_what_another_window_wrote() {
    let root = tempfile::tempdir().unwrap();
    let options = options(&root);
    let (mut here, _, other) = two_sessions(&root);
    here.action(Action::New).unwrap();
    here.action(Action::Insert("mine".into())).unwrap();
    let scratch = here.tab.screen.tab.unwrap();
    open(&mut here, &root, "z");
    leave_only(&mut here, "z");

    let mut there = window(&options);
    let same = tab(&there, &label(&here, scratch));
    there.switch_tab(same).unwrap();
    settle(&mut there, |there| !there.tab.screen.loading);
    there.action(Action::Command(Command::SelectAll)).unwrap();
    there.action(Action::Insert("theirs".into())).unwrap();
    there.shared.as_mut().unwrap().checkpoint_due = Instant::now();
    settle(&mut there, |there| !there.awaits_checkpoint(same));
    settle(&mut here, |here| here.awaits_refresh(scratch));
    drop(there);

    let name = label(&here, scratch);
    move_to(&mut here, other, &[&name]).unwrap();
    assert_eq!(rest(&here, scratch), Rest::Asleep);
    select(&mut here, other);
    here.switch_tab(scratch).unwrap();
    settle(&mut here, |here| here.tab.info.as_ref().unwrap().len == 6);
    assert_eq!(contents(&mut here), "theirs");
}

/// C5, C15: a scratch goes to sleep only when the profile has its text, so
/// nothing is lost when the window dies after it slept.
#[test]
fn a_scratch_stays_awake_until_the_profile_has_its_text() {
    let root = tempfile::tempdir().unwrap();
    let options = options(&root);
    let mut local = window(&options);
    local.awake_limit = 1;
    open(&mut local, &root, "z");
    local.action(Action::New).unwrap();
    local.action(Action::Insert("not stored".into())).unwrap();
    let scratch = local.tab.screen.tab.unwrap();
    let name = label(&local, scratch);
    let later = Instant::now() + Duration::from_secs(3600);
    local.shared.as_mut().unwrap().checkpoint_due = later;
    local.switch_tab(tab(&local, "z")).unwrap();
    for _ in 0..5 {
        local.rest_due = None;
        local.poll_background();
        assert_eq!(rest(&local, scratch), Rest::Awake);
    }
    local.shared.as_mut().unwrap().checkpoint_due = Instant::now();
    let running = |local: &Coordinator| {
        let shared = local.shared.as_ref().unwrap();
        shared.checkpoint.is_some() || shared.checkpoint_ack.is_some()
    };
    settle(&mut local, |local| {
        assert!(!running(local) || rest(local, scratch) == Rest::Awake);
        rest(local, scratch) == Rest::Asleep
    });
    // The window dies here, without quitting.
    drop(local);
    let mut next = window(&options);
    next.switch_tab(tab(&next, &name)).unwrap();
    settle(&mut next, |next| !next.tab.screen.loading);
    assert_eq!(contents(&mut next), "not stored");
}

/// C5: a tab whose save waits for another process stays awake until the save
/// has ended.
#[test]
fn a_tab_whose_save_waits_for_a_lock_stays_awake() {
    let root = tempfile::tempdir().unwrap();
    let options = options(&root);
    let mut local = window(&options);
    local.awake_limit = 1;
    open(&mut local, &root, "ab");
    let a = tab(&local, "a");
    local.switch_tab(a).unwrap();
    local.action(Action::Insert("mine ".into())).unwrap();
    let lock = crate::recovery::open_file_save_lock(&options.root).unwrap();
    let held = crate::recovery::lock_file(&lock, &Cancellation::default()).unwrap();
    local.action(Action::Save(None)).unwrap();
    local.switch_tab(tab(&local, "b")).unwrap();
    for _ in 0..5 {
        local.rest_due = None;
        local.poll_background();
        assert_eq!(rest(&local, a), Rest::Awake);
    }
    drop(held);
    settle(&mut local, |local| rest(local, a) == Rest::Asleep);
    assert_eq!(
        fs::read_to_string(root.path().join("a")).unwrap(),
        "mine a\n"
    );
    assert!(!local.state(a).unwrap().screen.modified);
}

/// C16: every tab has its caret and its scroll position again after a visit to
/// another session, after a restart, and after a move, whether it slept or
/// not.
#[test]
fn positions_of_sleeping_tabs_are_kept() {
    const TABS: u64 = 30;
    let root = tempfile::tempdir().unwrap();
    let (mut local, home, other) = two_sessions(&root);
    let size = Action::Size {
        width: 40,
        height: 10,
        generation: 1,
        search_cover: 0,
        numbers: false,
    };
    local.action(size.clone()).unwrap();
    local.awake_limit = 3;
    let name = |n: u64| format!("f{n:02}");
    // Each tab's caret is on its own line, and its top line above that.
    let line = |n: u64| 20 + n;
    let text: String = (0..80).map(|n| format!("line {n}\n")).collect();
    for n in 0..TABS {
        let path = root.path().join(name(n));
        fs::write(&path, &text).unwrap();
        local.open_and_switch(&path).unwrap();
        local.go_to_line(line(n)).unwrap();
        let right = Command::Move(Movement::Right, false);
        for _ in 0..n % 5 {
            local.action(Action::Command(right)).unwrap();
        }
        local.action(Action::Scroll(1, 0)).unwrap();
    }
    let place = |local: &Coordinator| (local.tab.screen.position, local.tab.top);
    let mut places = Vec::new();
    for n in 0..TABS {
        local.switch_tab(tab(&local, &name(n))).unwrap();
        places.push(place(&local));
        let start = text
            .lines()
            .take(line(n) as usize)
            .map(|line| line.len() + 1);
        let caret = start.sum::<usize>() as u64 + n % 5;
        assert_eq!(places.last().unwrap().0.caret, caret);
    }
    let look = |local: &mut Coordinator, n: u64, when: &str| {
        local.switch_tab(tab(local, &name(n))).unwrap();
        settle(local, |local| !local.tab.screen.loading);
        assert_eq!(place(local), places[n as usize], "{} {when}", name(n));
    };
    settle(&mut local, |local| local.awake.len() <= 3);
    select(&mut local, other);
    select(&mut local, home);
    for n in 0..TABS {
        look(&mut local, n, "after a visit to a session");
    }
    settle(&mut local, |local| local.awake.len() <= 3);
    let moved = tab(&local, &name(4));
    assert_eq!(rest(&local, moved), Rest::Asleep);
    move_to(&mut local, other, &[&name(4)]).unwrap();
    assert_eq!(rest(&local, moved), Rest::Asleep);
    quit(local);

    let mut local = window(&options(&root));
    local.action(size).unwrap();
    select(&mut local, home);
    for n in (0..TABS).filter(|n| *n != 4) {
        look(&mut local, n, "after a restart");
    }
    select(&mut local, other);
    look(&mut local, 4, "after a move and a restart");
}
