//! Find and Replace All over tabs that sleep while something else changes their texts:
//! another program the file, or another window the scratch.

use super::{
    many_tests::{Many, TEXT, window},
    *,
};
use crate::editor::{session::Rest, tests::contents};
use std::fs;

const COUNT: usize = 8;

/// What another program writes.
const NEWER: &str = "another program wrote\nthis needle\n";

/// The number of matches in each tab, and the tabs whose results are said to be whole.
fn found(many: &Many) -> Vec<u64> {
    let outcomes = many.outcomes();
    let whole = |outcome: &(u64, &str)| assert_eq!(outcome.1, COMPLETE);
    outcomes
        .iter()
        .inspect(|it| whole(it))
        .map(|it| it.0)
        .collect()
}

/// Run the editor until tab `n` has the text that its file has.
fn until_refreshed(many: &mut Many, n: usize) {
    let (tab, path) = (many.tabs[n], many.file(n));
    many.until("it was not refreshed", |worker| {
        let info = worker.state(tab).unwrap().info.as_ref().unwrap();
        info.file_observation == document::observe(&path).ok()
    });
}

/// The row of the list that has the match of tab `n`.
fn row_of(many: &mut Many, n: usize) -> u64 {
    let label = format!("{n:04}.txt");
    let rows = many.rows();
    rows.iter().position(|row| row.0 == label).unwrap() as u64
}

/// Choose a row of the list, and run the editor until its match is the current one.
fn choose(many: &mut Many, row: u64) {
    let navigation = &many.worker.view_cancel.search_navigation;
    let navigation = navigation.fetch_add(1, Ordering::AcqRel) + 1;
    let request = PageRequest {
        generation: many.worker.search.status.rows.generation,
        start: row,
        jump: Some(row),
        navigation: Some(navigation),
    };
    many.worker.action(Action::SearchPage(request)).unwrap();
    many.until("the match was not shown", |worker| {
        worker.search.status.rows.current == Some(row)
    });
}

/// A search finds what is in the files by now, and leaves the tabs as they are: asleep,
/// with the text that they had.
#[test]
fn a_search_takes_the_text_that_a_file_has_by_now() {
    let mut many = Many::visited(COUNT, 2);
    assert!((0..COUNT - 2).all(|n| many.rest(n) == Rest::Asleep));
    // More matches than before, none, and the only ones with this text.
    fs::write(many.file(1), format!("{NEWER}{NEWER}")).unwrap();
    fs::write(many.file(2), "nothing any more\n").unwrap();
    fs::write(many.file(3), NEWER).unwrap();
    for folder in [false, true] {
        match folder {
            false => many.search(Operation::First),
            true => many.search_folder(Operation::List, Some(1), "thread"),
        }
        assert_eq!(found(&many), [1, 2, 0, 1, 1, 1, 1, 1], "folder: {folder}");
        let rows = many.rows();
        let of_tab = rows.iter().filter(|row| row.0 == "0003.txt");
        let of_tab: Vec<_> = of_tab.map(|row| (row.1, row.3.as_str())).collect();
        assert_eq!(of_tab, [(2, "this [needle]")]);
        for n in 1..4 {
            assert_eq!(many.rest(n), Rest::Asleep, "the search woke it");
        }
    }
}

/// The match that the user goes to is in the text that the tab gets as it is shown. Undo
/// goes back to the one it had.
#[test]
fn a_match_in_a_newer_text_is_gone_to() {
    for by_row in [true, false] {
        let mut many = Many::visited(COUNT, 2);
        fs::write(many.file(3), NEWER).unwrap();
        many.search(Operation::First);
        if by_row {
            let row = row_of(&mut many, 3);
            choose(&mut many, row);
        } else {
            for _ in 0..3 {
                many.search(Operation::Next);
            }
        }
        let current = many.worker.search.status.current.clone().unwrap();
        assert_eq!((current.tab, current.range), (many.tabs[3], 27..33));
        let screen = &many.worker.tab.screen;
        assert_eq!(
            (screen.tab, screen.position.caret),
            (Some(many.tabs[3]), 27)
        );
        assert_eq!(contents(&mut many.worker), NEWER);
        // Its results are as good as before.
        many.poll();
        assert_eq!(found(&many), [1; COUNT]);
        many.undo();
        assert_eq!(contents(&mut many.worker), format!("{TEXT} 3\n"));
    }
}

/// What was found stays listed when the tab is shown, as it gets the text that was
/// searched. It is gone when the user changes the old text before that, or the new one
/// before the search has looked at the tab again.
#[test]
fn results_in_a_newer_text_follow_the_tab() {
    for (changes_old, changes_new) in [(false, false), (true, false), (false, true)] {
        let mut many = Many::visited(COUNT, 2);
        fs::write(many.file(3), NEWER).unwrap();
        many.search(Operation::First);
        many.worker.switch_tab(many.tabs[3]).unwrap();
        if changes_new {
            let search = std::mem::take(&mut many.worker.search);
            until_refreshed(&mut many, 3);
            many.worker.search = search;
        }
        if changes_old || changes_new {
            many.worker.action(Action::Insert("mine ".into())).unwrap();
            many.until("they are still listed", |worker| {
                worker.search.status.rows.count == COUNT as u64 - 1
            });
            assert_eq!(many.outcomes()[3], (0, STALE));
            continue;
        }
        until_refreshed(&mut many, 3);
        many.poll();
        assert_eq!(found(&many), [1; COUNT]);
        let row = row_of(&mut many, 3);
        choose(&mut many, row);
    }
}

/// A Replace All changes the text that a file has by now, so the tab can be saved. Both
/// the replacement and what the other program did can be undone.
#[test]
fn a_replace_all_changes_the_text_that_a_file_has_by_now() {
    for folder in [false, true] {
        let mut many = Many::visited(COUNT, 2);
        for n in 1..4 {
            fs::write(many.file(n), format!("{n} {NEWER}")).unwrap();
        }
        fs::write(many.file(4), "nothing any more\n").unwrap();
        if folder {
            many.search_folder(Operation::List, Some(1), "thread");
            many.search_folder(Operation::ReplaceAll, None, "thread");
        } else {
            many.search(Operation::First);
            many.search(Operation::ReplaceAll);
        }
        let status = &many.worker.search.status;
        assert_eq!((status.changed, status.processed), (7, 7), "{folder}");
        assert_eq!(status.notices, [""; 0]);
        assert_eq!(many.rest(4), Rest::Asleep, "it has nothing to replace");
        many.worker.action(Action::SaveAll).unwrap();
        many.until("they were not saved", |worker| {
            !worker.is_saving_all() && worker.saving.is_none() && worker.saves.is_empty()
        });
        for n in 1..4 {
            let expected = format!("{n} another program wrote\nthis thread\n");
            assert_eq!(fs::read_to_string(many.file(n)).unwrap(), expected);
            assert_eq!(many.contents(n), expected);
            many.undo();
            assert_eq!(contents(&mut many.worker), format!("{n} {NEWER}"));
            many.undo();
            assert_eq!(contents(&mut many.worker), format!("{TEXT} {n}\n"));
        }
        assert!(many.failures().is_empty());
    }
}

/// What the user confirms is counted in the text that is replaced, also in a tab that was
/// shown a moment ago.
#[test]
fn a_count_waits_for_the_text_that_a_file_has_by_now() {
    let mut many = Many::visited(COUNT, 2);
    fs::write(many.file(3), format!("{NEWER}{NEWER}")).unwrap();
    many.worker.switch_tab(many.tabs[3]).unwrap();
    many.search_folder(Operation::List, Some(1), "thread");
    let (_, counts) = many.worker.search.status.counted.unwrap();
    assert_eq!(counts.tab_matches, COUNT as u64 + 1);
    many.search_folder(Operation::ReplaceAll, None, "thread");
    let status = &many.worker.search.status;
    assert_eq!(
        (status.changed, status.processed),
        (COUNT, COUNT as u64 + 1)
    );
    assert_eq!(status.notices, [""; 0]);
}

/// When there are more tabs than can have unsaved changes, a Replace All counts first
/// those that it will change. It counts them in the newer text, too.
#[test]
fn a_plan_counts_in_the_text_that_a_file_has_by_now() {
    let mut many = Many::visited(COUNT, 2);
    many.worker.fill_claims(many.tabs[0], COUNT - 1);
    fs::write(many.file(3), "without a match\n").unwrap();
    many.worker.switch_tab(many.tabs[3]).unwrap();
    assert!(many.worker.catches_up(many.tabs[3]));
    many.search(Operation::ReplaceAll);
    let status = &many.worker.search.status;
    assert_eq!(status.changed, COUNT - 1, "{}", status.message);
}

/// A file that is gone, or has no text that ede can open, leaves the tab with the text
/// that it has, awake or not. That is what is searched and changed.
#[test]
fn a_file_without_a_text_leaves_a_sleeping_tab_its_own() {
    let mut many = Many::visited(COUNT, 2);
    fs::remove_file(many.file(1)).unwrap();
    fs::write(many.file(2), format!("{TEXT}\0{TEXT}")).unwrap();
    fs::write(many.file(3), [TEXT.as_bytes(), b"\xff\n"].concat()).unwrap();
    many.search(Operation::First);
    assert_eq!(found(&many), [1; COUNT]);
    assert!((1..4).all(|n| many.rest(n) == Rest::Asleep));
    many.search(Operation::ReplaceAll);
    assert_eq!(many.worker.search.status.changed, COUNT);
    for n in 1..4 {
        assert_eq!(many.contents(n), format!("thread {n}\n"));
        assert!(many.modified(n));
    }
}

/// A text that is too large to be searched where it lies is searched in its tab, as one
/// that is not loaded is.
#[test]
fn a_large_newer_text_is_searched_in_its_tab() {
    let mut many = Many::visited(COUNT, 2);
    let limits = folder::Limits {
        size: 1_000,
        ..folder::Limits::default()
    };
    many.worker.search.limits = Some(limits);
    let large = format!("{}{NEWER}", "some text to fill it\n".repeat(100));
    fs::write(many.file(3), &large).unwrap();
    many.search(Operation::First);
    assert_eq!(found(&many), [1; COUNT]);
    let row = row_of(&mut many, 3);
    choose(&mut many, row);
    assert_eq!(contents(&mut many.worker), large);
}

/// A file that another program writes to all the time never has a text to wait for. A
/// Replace All goes on then, with the one that the tab has.
#[test]
fn a_replace_all_does_not_wait_for_a_file_that_never_settles() {
    let mut many = Many::visited(COUNT, 2);
    let (path, stop) = (
        many.file(3),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    );
    let writes = stop.clone();
    let writer = thread::spawn(move || {
        for n in 0.. {
            if writes.load(Ordering::Acquire) {
                break;
            }
            fs::write(&path, format!("{n} {TEXT}\n")).unwrap();
            thread::sleep(Duration::from_millis(20));
        }
    });
    many.search(Operation::ReplaceAll);
    stop.store(true, Ordering::Release);
    writer.join().unwrap();
    assert_eq!(many.worker.search.status.changed, COUNT);
    assert!(many.modified(3));
}

/// A scratch that another window changed while its tab slept here has the newer text for
/// a search and for a Replace All. The search goes on when the tab gets that.
#[test]
fn a_scratch_of_another_window_is_searched_as_it_is_by_now() {
    let root = tempfile::tempdir().unwrap();
    let (mut worker, events) = window(root.path(), 2);
    let tabs = (0..6).map(|n| {
        worker.action(Action::New).unwrap();
        let text = format!("{TEXT} {n}\n");
        worker.action(Action::Insert(text)).unwrap();
        worker.tab.screen.tab.unwrap()
    });
    let tabs: Vec<_> = tabs.collect();
    let mut here = Many::of(root, worker, events, tabs);
    here.until("they did not sleep", |worker| worker.awake.len() <= 2);
    assert_eq!(here.rest(1), Rest::Asleep);
    let label = here.worker.label_of(here.tabs[1]);

    let (mut there, _events) = window(here.root.path(), 2);
    let same = there.tabs.iter().find(|tab| tab.label == label).unwrap().id;
    there.switch_tab(same).unwrap();
    there.action(Action::Command(Command::SelectAll)).unwrap();
    there.action(Action::Insert(NEWER.into())).unwrap();
    there.hasten_checkpoints();
    let behind = here.tabs[1];
    let deadline = crate::test_support::deadline();
    while !here.worker.awaits_refresh(behind) {
        assert!(Instant::now() < deadline, "the other window stored nothing");
        there.poll_background();
        here.poll();
    }
    for operation in [Operation::First, Operation::ReplaceAll] {
        here.search(operation);
        let status = &here.worker.search.status;
        if operation == Operation::First {
            assert_eq!(found(&here), [1; 6]);
            assert_eq!(here.rest(1), Rest::Asleep, "the search woke it");
            let rows = here.rows();
            assert!(rows.iter().any(|row| row.3 == "this [needle]"), "{rows:?}");
        } else {
            assert_eq!((status.changed, status.notices.len()), (6, 0), "{status:?}");
        }
    }
    assert_eq!(here.contents(1), "another program wrote\nthis thread\n");
    here.undo();
    assert_eq!(contents(&mut here.worker), NEWER);
    here.undo();
    assert_eq!(contents(&mut here.worker), format!("{TEXT} 1\n"));
}
