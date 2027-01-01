//! The text of a web page that is saved to a server.

use super::{entries::Gate, *};

/// Why ede does not know at the end whether the file is on the server.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Unknown {
    /// The user gives the save up while the server does not answer to its last step.
    Silent,
    /// The user gives it up while the server is away.
    Away,
    /// Somebody else has changed the new file at once.
    Changed,
}

impl Window {
    /// What Escape does to an export.
    fn give_up_export(&self) {
        let export = self.local.view_cancel.export.lock().unwrap();
        export.as_ref().unwrap().cancel();
    }

    fn is_page(&self, tab: TabId) -> bool {
        let screen = &self.local.tab.screen;
        screen.tab == Some(tab) && screen.stream.is_some() && screen.path.is_none()
    }

    /// The server leaves what waits at `gate` without an answer.
    #[track_caller]
    fn falls_silent(&mut self, gate: Gate) {
        let files = self.files();
        files.give_up();
        self.until("still there", |_| files.are_gone());
        drop(gate);
    }
}

/// A page that is saved to its server stays in its tab until the file is there for sure.
/// Nobody says that it is saved as long as ede can not know.
#[test]
fn a_page_stays_when_nobody_knows_whether_it_is_saved() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let copy = setup.remote.path("copy.txt");
    let mut window = setup.window();
    window.open(&[&notes]);
    let _pages = window.open_page();
    let page = window.tab("page.txt");
    let ends = Ends::of(&window);
    for (step, why) in [
        (Step::Swap, Unknown::Silent),
        (Step::Confirm, Unknown::Silent),
        (Step::Swap, Unknown::Away),
        (Step::Confirm, Unknown::Away),
        (Step::Confirm, Unknown::Changed),
    ] {
        for is_save_as in [true, false] {
            let case = format!("{step:?}, {why:?}, Save As {is_save_as}");
            ends.nowhere();
            let gate = Gate::at(&window, step);
            window.told();
            window.act(match is_save_as {
                true => Action::SaveRemoteCopy(page, copy.clone()),
                false => Action::ExportRetained(page, copy.clone()),
            });
            gate.reached(&mut window);
            match why {
                Unknown::Silent => {
                    window.give_up_export();
                    window.falls_silent(gate);
                }
                Unknown::Away => {
                    setup.remote.server.go();
                    window.files().cut();
                    drop(gate);
                    window.until("not away", |window| window.away().is_some());
                    window.give_up_export();
                }
                Unknown::Changed => {
                    fs::write(&copy, "theirs\n").unwrap();
                    drop(gate);
                }
            }
            window.until("no end", |window| window.local.export.is_none());
            let reason = match why {
                Unknown::Changed => "Destination changed; save conflict",
                _ => "Operation cancelled",
            };
            let said = format!("It is not known whether copy.txt is on web1: {reason}");
            assert!(window.told().contains(&said), "{case}");
            assert!(window.is_page(page), "{case}");
            assert_eq!(window.tabs(), ["notes.txt", "page.txt"], "{case}");
            assert_eq!(copy.exists(), step == Step::Confirm, "{case}");
            setup.remote.server.come_back();
            let _ = fs::remove_file(&copy);
        }
    }
    // It can be saved as before.
    ends.nowhere();
    window.act(Action::SaveRemoteCopy(page, copy.clone()));
    window.until("no end", |window| window.local.export.is_none());
    window.settled();
    assert_eq!(window.message(), "Saved copy.txt to web1");
    assert_eq!(window.tabs(), ["notes.txt", "copy.txt"]);
    assert_eq!(window.text(), "page\n");
    assert_eq!(setup.remote.names(), ["copy.txt", "notes.txt"]);
    window.close();
}

/// Who closes the tab meanwhile, or quits, still has the page: a close asks about its
/// text, and after a quit it is there again.
#[test]
fn a_close_during_the_save_of_a_page_does_not_end_it() {
    let Some(setup) = Setup::new() else { return };
    let notes = setup.remote.write("notes.txt", b"one\n");
    let copy = setup.remote.path("copy.txt");
    let mut window = setup.window();
    window.open(&[&notes]);
    let _pages = window.open_page();
    let page = window.tab("page.txt");
    let ends = Ends::of(&window);
    let said = "It is not known whether copy.txt is on web1: Operation cancelled";
    for after in [After::Close(page), After::Quit] {
        ends.nowhere();
        let gate = Gate::at(&window, Step::Swap);
        window.act(Action::SaveRemoteCopy(page, copy.clone()));
        gate.reached(&mut window);
        window.inbox.try_iter().count();
        window.act(Action::Guard(after));
        window.falls_silent(gate);
        window.until("no end", |window| window.local.export.is_none());
        let events: Vec<_> = window.inbox.try_iter().collect();
        let is_told = |event: &Event| matches!(event, Event::Exported(text) if text == said);
        let told = events.iter().position(is_told).expect("nobody was told");
        let asked = events[told..].iter().any(|event| match after {
            After::Close(_) => matches!(event, Event::StreamGuard(_, about, _) if *about == after),
            _ => matches!(event, Event::QuitTabs(..)),
        });
        assert!(asked, "{after:?}");
        assert!(window.is_page(page), "{after:?}");
        window.act(Action::CancelGuard);
    }
    let session = window.session();
    window.close();
    let mut next = setup.window();
    next.act(Action::SelectSession(session));
    assert_eq!(next.tabs(), ["notes.txt", "page.txt"]);
    next.act(Action::Switch(next.tab("page.txt")));
    next.until("no text", |window| {
        let stream = window.local.tab.screen.stream.as_ref();
        stream.is_some_and(|stream| stream.retained == 5)
    });
    assert!(!copy.exists());
    next.close();
}
