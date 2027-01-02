//! What an answer at Quit, or at the close of a tab, is about when edits come from
//! another window meanwhile, and Quit beside a Save All of restored edits.

use super::*;

/// Two windows with the same restored edits to a.txt. The user has typed more in the
/// second one, and its terminal is about to be closed. The first one shows a.txt, and
/// has unsaved changes in b.txt, too.
fn two_windows(place: &Place) -> (Window, Window) {
    place.write("b.txt", "other\n");
    let mut first = place.edited_again("a.txt");
    let mut second = first.beside(place, "a.txt");
    assert_eq!(second.text("a.txt"), "my file\n");
    second.act(Action::Insert("more ".into()));
    second.back_up();
    first.local.open_and_switch(&place.path("b.txt")).unwrap();
    first.settle();
    first.edit("b.txt", "typed ");
    first.show("a.txt");
    first.back_up();
    assert_eq!(contents(&mut first.local), "my file\n");
    (first, second)
}

impl Window {
    /// `other` is killed, and this window gets what was typed there into the tab on
    /// screen.
    #[track_caller]
    fn take_over(&mut self, other: Window) {
        other.kill();
        self.wait();
        self.until("not taken over", |window| {
            window.local.tab.screen.document.is_some()
                && contents(&mut window.local).contains("more")
        });
    }
}

/// C4, C12: edits that another window leaves to a tab after the question about it came
/// are not discarded by the answer. They are there at the next start.
#[test]
fn a_discard_at_quit_is_about_the_text_that_was_asked_about() {
    for is_answered in [false, true] {
        let place = Place::new();
        let (mut first, second) = two_windows(&place);
        let (answers, open) = match is_answered {
            true => (&[("a.txt", Discard)][..], "b.txt"),
            false => (&[][..], "a.txt"),
        };
        assert_eq!(first.quit_with(answers).as_deref(), Some(open));
        first.take_over(second);
        let asked = Said::Asks(After::QuitTab(first.tab(open)));
        let said = first.answer(asked, Discard);
        assert!(matches!(said, Said::GoesOn(_)), "{said:?}");
        let said = first.ask(Action::FinishQuit);
        assert!(matches!(said, Said::Ready), "{said:?}");
        first.local.close();
        assert_eq!(place.after_start("a.txt"), unsaved("my more file\n"));
        assert_eq!(place.after_start("b.txt"), saved("other\n"));
    }
}

/// C4, C12: a close asks again, about them.
#[test]
fn a_discard_at_a_close_is_about_the_text_that_was_asked_about() {
    for discards in [false, true] {
        let place = Place::new();
        let (mut first, second) = two_windows(&place);
        let tab = first.tab("a.txt");
        let Said::Asks(after) = first.ask(Action::Guard(After::Close(tab))) else {
            panic!("not asked");
        };
        first.take_over(second);
        let said = first.ask(Action::Discard(after, None));
        assert!(matches!(said, Said::AsksAboutKept(_)), "{said:?}");
        let expected = if discards {
            let said = first.ask(Action::DiscardKept(after));
            assert!(matches!(said, Said::GoesOn(_)), "{said:?}");
            first.act(Action::RemoveTab(tab));
            first.until("not closed", |window| {
                window.local.tabs.with_id(tab).is_none()
            });
            saved("file\n")
        } else {
            first.act(Action::CancelGuard);
            assert_eq!(first.text("a.txt"), "my more file\n");
            unsaved("my more file\n")
        };
        first.back_up();
        first.kill();
        assert_eq!(place.after_start("a.txt"), expected);
    }
}

/// C4, C12: the same when they come after the answer, in the moment before the tab goes.
/// Nothing had to be asked then.
#[test]
fn a_close_does_not_end_edits_that_have_just_come() {
    let place = Place::new();
    place.write("a.txt", "file\n");
    let mut first = place.start(&["a.txt"]);
    let mut second = first.beside(&place, "a.txt");
    second.act(Action::Insert("more ".into()));
    second.back_up();
    let tab = first.tab("a.txt");
    let said = first.ask(Action::Guard(After::Close(tab)));
    assert!(matches!(said, Said::GoesOn(_)), "{said:?}");
    first.take_over(second);
    let said = first.ask(Action::RemoveTab(tab));
    assert!(matches!(said, Said::AsksAgain(_)), "{said:?}");
    assert_eq!(first.text("a.txt"), "more file\n");
    first.kill();
    assert_eq!(place.after_start("a.txt"), unsaved("more file\n"));
}

/// C10 of Save All: after a crash it loads one restored tab after the other. Quit waits
/// for those that it has not loaded yet, before the first one has its turn, and during
/// that of the last one.
#[test]
fn quit_waits_for_the_save_all_of_restored_edits() {
    for turn in [None, Some("1.txt"), Some("7.txt")] {
        let place = Place::new();
        let names: Vec<_> = (0..8).map(|number| format!("{number}.txt")).collect();
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        for name in &names {
            place.write(name, "file\n");
        }
        let mut window = place.start(&names);
        for name in &names {
            window.edit(name, "my ");
        }
        window.back_up();
        window.kill();

        let mut window = place.start(&["0.txt"]);
        assert_eq!(window.text("0.txt"), "my file\n");
        if turn.is_none() {
            // Nothing that is loaded has unsaved changes then.
            window.act(Action::Save(None));
            window.until("not saved", |_| place.read("0.txt") == "my file\n");
            window.settle();
        }
        window.act(Action::SaveAll);
        if let Some(name) = turn {
            let tab = window.tab(name);
            window.until("it had no turn", |window| {
                window.local.has_save_all_turn(tab)
            });
            let document = window.local.state(tab).unwrap().screen.document;
            assert!(document.is_none(), "it is loaded already");
        }
        assert_eq!(window.quit_with(&[]), None);
        window.local.close();
        for name in &names {
            assert_eq!(place.read(name), "my file\n", "{name}, {turn:?}");
        }
    }
}
