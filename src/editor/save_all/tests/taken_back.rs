//! A Save All whose tab the user closes meanwhile, and one that has to wait for
//! another window.

use super::*;
use crate::{document::Cancellation, recovery};

impl Desk {
    fn profile(&self) -> PathBuf {
        self.root.path().join("state")
    }

    /// Run a Save All until the save of `first` waits, because another window
    /// renames something. `then` is done before that ends.
    fn beside_a_rename(&mut self, then: impl FnOnce(&mut Self)) {
        let lock = recovery::open_file_save_lock(&self.profile()).unwrap();
        let held = recovery::lock_file(&lock, &Cancellation::default()).unwrap();
        self.inbox.try_iter().for_each(drop);
        self.act(Action::SaveAll);
        for _ in 0..5 {
            self.step();
        }
        assert!(self.local.saving.is_none() && self.local.saves.len() == 1);
        then(self);
        drop(held);
    }

    /// Ask about closing this tab, and answer Save.
    #[track_caller]
    fn close_with_save(&mut self, name: &str) {
        let after = After::Close(self.tab(name));
        assert_eq!(self.guard(after, 5), Asked::Question(None));
        self.act(Action::SaveGuard(after, None));
        self.step();
        assert!(self.local.waiting_guard.is_some());
    }

    /// Wait until the window is told of this tab's own save.
    #[track_caller]
    fn hears_of(&mut self, name: &str) -> SaveResult {
        let id = self.tab(name);
        let mut heard = None;
        self.until("nobody was told", |desk| {
            heard = desk.inbox.try_iter().find_map(|event| match event {
                Event::Saved(tab, result, _) if tab == id => Some(result),
                _ => None,
            });
            heard.is_some()
        });
        heard.unwrap()
    }
}

/// The user closes the tab whose save waits, with Save. Whatever comes of that
/// save, the question hears of it, and not only the Save All.
#[test]
fn a_close_hears_of_the_save_of_a_save_all() {
    let mut desk = Desk::new();
    desk.open(&["a", "b"]);
    desk.edit("b", "mine ");
    desk.edit("a", "mine ");
    desk.beside_a_rename(|desk| {
        desk.close_with_save("a");
        fs::write(desk.path("a"), "theirs").unwrap();
    });
    let result = desk.hears_of("a");
    assert!(matches!(result, SaveResult::Conflict(_)), "{result:?}");
    assert_eq!(desk.read("a"), "theirs");

    // A save that does not even begin.
    let mut desk = Desk::new();
    desk.open(&["a", "b"]);
    desk.edit("b", "mine ");
    desk.edit("a", "mine ");
    let mut peer = window(&Options {
        root: desk.profile(),
        ..Options::default()
    });
    desk.beside_a_rename(|desk| desk.close_with_save("a"));
    peer.rename_entry(&desk.path("a"), "new".as_ref()).unwrap();
    assert_eq!(desk.hears_of("a"), SaveResult::Failed);
    assert!(desk.local.waiting_guard.is_none());
}

/// Chosen again while it runs, a tab can be saved in its first turn and not in the
/// second one. It counts once.
#[test]
fn a_tab_counts_once() {
    let gate = SaveGate::pause_publication();
    let mut desk = Desk::gated(gate.clone());
    desk.open(&["a", "b"]);
    desk.edit("b", "1 ");
    desk.edit("a", "1 ");
    desk.start(&gate);
    desk.act(Action::Insert("2 ".into()));
    desk.act(Action::SaveAll);
    gate.release();
    desk.until("a is not saved", |desk| desk.read("a") == "1 a");
    fs::write(desk.path("a"), "theirs").unwrap();
    let report = desk.report();
    assert_eq!(labels(&report.left), ["a: changed on disk"]);
    assert_eq!(report.saved, 1);
}

/// Quit waits for a Save All that runs, also when it asks about a file first that
/// had its turn and could not be saved.
#[test]
fn quit_waits_after_a_conflict() {
    let gate = SaveGate::pause_publication();
    let mut desk = Desk::gated(gate.clone());
    desk.open(&["a", "b", "c"]);
    for name in ["c", "b", "a"] {
        desk.edit(name, "mine ");
    }
    fs::write(desk.path("a"), "theirs").unwrap();
    desk.act(Action::SaveAll);
    // It is the save of b that has begun.
    desk.until("a had no turn", |desk| {
        !desk.local.save_all[0].left.is_empty() && desk.local.saving.is_some()
    });
    gate.wait_until_blocked();
    let after = After::QuitTab(desk.tab("a"));
    assert_eq!(desk.guard(After::Quit, 1), Asked::GoesOn);
    desk.local.active_sequence = 2;
    desk.act(Action::Guard(after));
    gate.release();
    let Asked::Stops(report) = desk.asked(2) else {
        panic!("it does not wait");
    };
    assert_eq!(labels(&report.left), ["a: changed on disk"]);
    assert_eq!(report.saved, 2);
}
