//! Save All and Keep All, as they are seen and used in the window.

use super::*;
use crate::document::IoPoint;

/// Files of this computer, each open with its name as text.
fn start_with(desk: &Desk, size: (u16, u16), names: &[&str]) -> Program {
    let paths: Vec<_> = names.iter().map(|name| desk.here().join(name)).collect();
    for (path, name) in paths.iter().zip(names) {
        fs::write(path, name).unwrap();
    }
    let ede = desk.launch(size, |startup| {
        startup.paths = paths;
        Vec::new()
    });
    ede.has_loaded();
    ede
}

impl Program {
    /// Show each of these tabs and type into it.
    #[track_caller]
    fn edits(&mut self, names: &[&str]) {
        for name in names {
            self.click(&format!("{name} ×"));
            self.sees(&format!("1 {name}"));
            self.has_loaded();
            self.write("mine ");
            self.sees(&format!("1 mine {name}"));
        }
    }

    /// The question whose first line ends with this.
    #[track_caller]
    fn asks_about(&self, end: &str) {
        self.until(&format!("no question about {end}"), |_| {
            self.has_dialog() && self.dialog()[1].ends_with(end)
        });
    }

    /// Wait until the list takes keys.
    fn stops_typing(&self) {
        thread::sleep(crate::app::save_all::QUIET);
    }

    /// A click that is no part of a double-click.
    #[track_caller]
    fn clicks_later(&mut self, text: &str) {
        thread::sleep(crate::input::CLICK_INTERVAL);
        self.click(text);
    }

    /// Give an answer that is the last one.
    #[track_caller]
    fn ends_with_click(self, text: &str) {
        let (column, row) = self.place(text);
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            let event = MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            };
            self.keys.send(Input::Pointer(event)).unwrap();
        }
        self.has_ended();
    }

    /// Open a session of this computer.
    #[track_caller]
    fn new_session(&mut self, name: &str) {
        self.command(Command::Sessions);
        self.sees("[New]");
        self.click("[New]");
        self.sees("New session");
        self.write(name);
        self.press(KeyCode::Enter);
        self.has_closed();
        self.sees(&format!("{name}< [Tabs]"));
        self.has_loaded();
    }

    #[track_caller]
    fn opens(&mut self, desk: &Desk, name: &str) {
        fs::write(desk.here().join(name), name).unwrap();
        self.command(Command::Open);
        self.sees("Path");
        self.replace(&desk.here().join(name).display().to_string());
        self.press(KeyCode::Enter);
        self.has_closed();
        self.sees(&format!("1 {name}"));
        self.has_loaded();
    }
}

fn read(desk: &Desk, name: &str) -> String {
    fs::read_to_string(desk.here().join(name)).unwrap()
}

/// C4, C17: the command in the menu, with its shortcut, and what the status row says.
#[test]
fn save_all_tells_what_it_saved() {
    let Some(desk) = Desk::new() else { return };
    let mut ede = start_with(&desk, WIDE, &["a", "b", "c"]);
    ede.command(Command::SaveAll);
    ede.sees("No unsaved changes in this Session");
    ede.edits(&["a", "b"]);
    ede.command(Command::Menu);
    ede.sees("Save As");
    let menu = ede.dialog();
    let item = |label: &str| menu.iter().position(|line| line.contains(label)).unwrap();
    assert_eq!(item("Save All"), item("Save As") + 1);
    ede.press(KeyCode::Tab);
    for _ in 0..5 {
        ede.press(KeyCode::Down);
    }
    ede.sees("Save All  Shift+F4 / Alt+Cmd+S");
    ede.press(KeyCode::Enter);
    ede.sees("Saved 2 files");
    ede.until("still marked", |screen| !screen.contains("* "));
    assert_eq!(read(&desk, "a"), "mine a");

    ede.edits(&["c"]);
    ede.command(Command::New);
    ede.sees("Untitled 1");
    ede.has_loaded();
    ede.write("note");
    let key = KeyEvent::new(KeyCode::F(4), KeyModifiers::SHIFT);
    ede.give(Input::Key(key));
    ede.sees("Saved 1 file. No file name yet: Untitled 1");
    let modifiers = KeyModifiers::SUPER | KeyModifiers::ALT;
    let key = KeyEvent::new(KeyCode::Char('s'), modifiers);
    ede.give(Input::Key(key));
    ede.sees("Nothing saved. No file name yet: Untitled 1");
    assert_eq!(read(&desk, "c"), "mine c");
    ede.quits();
}

/// C3, C5, C15: the list of what was not saved. Its keys and the mouse, and what is
/// shown from it.
#[test]
fn what_is_not_saved_can_be_shown() {
    let Some(desk) = Desk::new() else { return };
    let mut ede = start_with(&desk, WIDE, &["a", "b", "c"]);
    ede.edits(&["a", "b", "c"]);
    for name in ["a", "b"] {
        fs::write(desk.here().join(name), "theirs").unwrap();
    }
    ede.command(Command::New);
    ede.has_loaded();
    ede.write("note");
    let list = |marked: usize| {
        let rows = [
            "a — changed on disk",
            "b — changed on disk",
            "Untitled 1 — no file name yet",
        ];
        let rows = rows.iter().enumerate();
        rows.map(|(at, row)| format!("{} {row}", if at == marked { ">" } else { " " }))
            .collect::<Vec<_>>()
    };
    ede.command(Command::SaveAll);
    ede.sees("Not saved");
    assert_eq!(ede.first_line(), "Saved 1 file. 3 Tabs were not saved:");
    assert_eq!(ede.dialog()[2..5], list(0));
    ede.sees("[Show Tab]  >Close<");
    assert_eq!(read(&desk, "c"), "mine c");
    // The user was typing, and goes on. That gets nowhere: not into the tab below,
    // and not into one of the list.
    ede.press(KeyCode::Tab);
    ede.write("more");
    ede.press(KeyCode::Enter);
    ede.write("more");
    ede.sees("[Show Tab]  >Close<");
    assert_eq!(ede.dialog()[2..5], list(0));
    ede.stops_typing();
    ede.press(KeyCode::Enter);
    ede.has_closed();
    assert!(ede.screen().contains("1 note "), "{}", ede.screen());
    ede.sees("Save All: 1 saved, 3 not saved: a, b and Untitled 1");

    ede.command(Command::SaveAll);
    ede.sees("│3 Tabs were not saved:");
    ede.stops_typing();
    ede.press(KeyCode::Down);
    ede.press(KeyCode::Down);
    ede.press(KeyCode::Down);
    ede.sees("> Untitled 1 — no file name yet");
    ede.press(KeyCode::Home);
    assert_eq!(ede.dialog()[2..5], list(0));
    ede.press(KeyCode::End);
    assert_eq!(ede.dialog()[2..5], list(2));
    ede.press(KeyCode::Up);
    assert_eq!(ede.dialog()[2..5], list(1));
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("1 mine b");
    ede.command(Command::Save);
    ede.sees("Save conflict — work retained");
    ede.press(KeyCode::Esc);
    ede.has_closed();

    // A click chooses, and a double click shows.
    ede.command(Command::SaveAll);
    ede.sees("│3 Tabs were not saved:");
    ede.click("Untitled 1 — no");
    assert_eq!(ede.dialog()[2..5], list(2));
    ede.click("a — changed");
    assert_eq!(ede.dialog()[2..5], list(0));
    // A key in between makes it two clicks.
    ede.stops_typing();
    ede.click("a — changed");
    ede.press(KeyCode::Up);
    ede.click("a — changed");
    assert_eq!(ede.dialog()[2..5], list(0));
    ede.click("a — changed");
    ede.has_closed();
    ede.sees("1 mine a");
    ede.command(Command::SaveAll);
    ede.sees("│3 Tabs were not saved:");
    ede.click("Untitled 1 — no");
    ede.stops_typing();
    ede.press(KeyCode::Tab);
    ede.sees(">Show Tab<");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("1 note");
    ede.command(Command::SaveAll);
    ede.sees("│3 Tabs were not saved:");
    ede.press(KeyCode::Esc);
    ede.has_closed();

    ede.resize(SMALL);
    ede.command(Command::SaveAll);
    ede.sees("Not saved");
    assert_eq!(
        ede.dialog()[1..5],
        [
            "3 Tabs were not saved:",
            "> a — changed on disk",
            "  b — changed on disk",
            "[Show Tab]  >Close<",
        ]
    );
    ede.stops_typing();
    ede.press(KeyCode::Down);
    ede.press(KeyCode::Down);
    assert_eq!(
        ede.dialog()[2..4],
        ["  b — changed on disk", "> Untitled 1 — no file name yet"]
    );
}

/// C9, C10: Quit with two sessions. One answer for each of them ends it, and what
/// was discarded before is not written.
#[test]
fn quit_offers_save_all_for_each_session() {
    let Some(desk) = Desk::new() else { return };
    let mut ede = start_with(&desk, WIDE, &["a", "b", "c"]);
    ede.edits(&["a", "b", "c"]);
    ede.new_session("Docs");
    for name in ["x", "y", "z"] {
        ede.opens(&desk, name);
        ede.write("mine ");
    }
    ede.command(Command::Quit);
    ede.asks_about("/a");
    let first = "Save your changes before continuing? Save All saves the 3 unsaved";
    assert_eq!(ede.dialog()[2..4], [first, "files in Session 1."]);
    ede.sees("[Save]  [Discard]  [Save All]  >Cancel<");
    ede.click("[Discard]");
    ede.asks_about("/b");
    ede.sees("Save All saves the 2 unsaved");
    ede.click("[Save All]");
    ede.asks_about("/x");
    assert_eq!(ede.dialog()[2..4], [first, "files in Docs."]);
    for (name, text) in [("a", "a"), ("b", "mine b"), ("c", "mine c"), ("x", "x")] {
        assert_eq!(read(&desk, name), text);
    }

    // Something is left, so ede stays open.
    fs::write(desk.here().join("y"), "theirs").unwrap();
    ede.clicks_later("[Save All]");
    ede.sees("ede stays open. Saved 2 files. 1 Tab was not saved:");
    assert_eq!(ede.dialog()[2], "> y — changed on disk");
    ede.press(KeyCode::Down);
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("1 mine y");
    ede.write("more ");

    // The first file is asked about anew, alone.
    ede.command(Command::Quit);
    ede.asks_about("/a");
    ede.sees("[Save]  [Discard]   >Cancel<");
    assert!(!ede.screen().contains("Save All saves"));
    ede.click("[Save]");
    ede.asks_about("/y");
    ede.ends_with_click("[Discard]");
    assert_eq!(read(&desk, "a"), "mine a");
    assert_eq!(read(&desk, "y"), "theirs");
}

/// C11: closing a session asks one question for all of its files, and stays when
/// something is left.
#[test]
fn a_close_offers_save_all() {
    let Some(desk) = Desk::new() else { return };
    let mut ede = desk.start();
    ede.new_session("Docs");
    for name in ["x", "y", "z"] {
        ede.opens(&desk, name);
        ede.write("mine ");
    }
    let closes = |ede: &mut Program| {
        ede.command(Command::Sessions);
        ede.sees("[Close Session]");
        ede.click("[Close Session]");
        ede.sees("Close Docs");
        ede.sees("[Confirm]");
        ede.click("[Confirm]");
    };
    fs::write(desk.here().join("z"), "theirs").unwrap();
    closes(&mut ede);
    ede.asks_about("/x");
    ede.sees("Save All saves the 3 unsaved");
    ede.click("[Save All]");
    ede.sees("Docs stays open. Saved 2 files. 1 Tab was not saved:");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    while !ede.screen().contains("1 z ") {
        ede.command(Command::Undo);
    }
    ede.click("x ×");
    ede.sees("1 mine x");
    ede.has_loaded();
    ede.write("more ");
    ede.click("y ×");
    ede.sees("1 mine y");
    ede.has_loaded();
    ede.write("more ");
    closes(&mut ede);
    ede.asks_about("/x");
    ede.click("[Save All]");
    ede.sees("Closed Docs");
    assert_eq!(read(&desk, "x"), "mine more x");
    assert_eq!(read(&desk, "y"), "mine more y");
    assert_eq!(read(&desk, "z"), "theirs");
    ede.quits();
}

/// C9: a user who answers one question after the other presses the same place, or
/// the same keys, each time. None of them meets another button there, whatever the
/// session of the file, its server and how many unsaved files are left.
#[test]
fn no_button_takes_the_place_of_another() {
    for size in [WIDE, SMALL] {
        let Some(desk) = Desk::new() else { return };
        desk.remote.write("b.txt", b"b.txt");
        let mut ede = start_with(&desk, WIDE, &["a"]);
        ede.edits(&["a"]);
        ede.new_session("Docs");
        for name in ["x", "y"] {
            ede.opens(&desk, name);
            ede.write("mine ");
        }
        open(&mut ede, &desk, "b.txt");
        ede.write("mine ");
        ede.resize(size);
        ede.command(Command::Quit);
        let buttons = ["[Save]", "[Discard]", "[Save All]", ">Cancel<"];
        let mut places = None;
        let questions = ["/a", "/x", "/y", "/b.txt on web1"];
        for question in questions {
            ede.asks_about(question);
            let now = buttons.map(|button| ede.place(button));
            assert_eq!(*places.get_or_insert(now), now, "{question}");
            if question != questions[3] {
                ede.clicks_later("[Save]");
            }
        }
        thread::sleep(crate::input::CLICK_INTERVAL);
        ede.ends_with_click("[Save]");
        for name in ["a", "x", "y"] {
            assert_eq!(read(&desk, name), format!("mine {name}"));
        }
        let text = fs::read_to_string(desk.remote.path("b.txt")).unwrap();
        assert_eq!(text, "mine b.txt");
    }
}

/// C13, C15: the question on a server as the connection goes and comes. What stands
/// where Discard is never changes.
#[test]
fn keep_all_takes_the_place_of_save_all() {
    let Some(desk) = Desk::new() else { return };
    for name in ["a.txt", "b.txt", "c.txt"] {
        desk.remote.write(name, name.as_bytes());
    }
    let mut ede = desk.start();
    open(&mut ede, &desk, "a.txt");
    ede.write("mine ");
    for name in ["b.txt", "c.txt"] {
        ede.address(&format!("ssh://web1{}/{name}", desk.remote.home()));
        ede.press(KeyCode::Enter);
        ede.has_closed();
        ede.sees(&format!("1 {name}"));
        ede.has_loaded();
        ede.write("mine ");
    }
    ede.command(Command::Quit);
    let with_save = "[Save]       [Discard]  [Save All]  >Cancel<";
    ede.sees(with_save);
    ede.sees("Save All saves the 3 unsaved");
    let place = ede.place("[Discard]");
    ede.lose(&desk);
    ede.sees("[Keep Edits] [Discard]  [Keep All]  >Cancel<");
    assert_eq!(ede.place("[Discard]"), place);
    assert_eq!(
        ede.dialog()[2..5],
        [
            "web1 is not connected, so this file cannot be saved now. Keep Edits",
            "stores your text on this computer until you reconnect the Session.",
            "Keep All does so for the 3 unsaved files in Session 1 @ web1.",
        ]
    );
    ede.resize(SMALL);
    assert_eq!(
        ede.dialog()[2..5],
        [
            "Keep All keeps 3 unsaved files.",
            "[Keep Edits] [Discard]",
            "[Keep All]  >Cancel<",
        ]
    );
    let small = ede.place("[Discard]");
    desk.remote.server.come_back();
    ede.connections.pass(ede.hold().next_try());
    ede.sees("[Save]       [Discard]");
    assert_eq!(ede.dialog()[2], "Save All saves 3 unsaved files.");
    assert_eq!(ede.place("[Discard]"), small);
    ede.resize(WIDE);
    ede.sees(with_save);
    ede.lose(&desk);
    ede.sees("[Keep All]");

    // The edits of the second file can not be stored: that is asked about.
    ede.click("[Keep Edits]");
    ede.asks_about("/b.txt on web1");
    ede.sees("[Keep All]");
    desk.faults.set(Some(IoPoint::Write));
    ede.click("[Keep All]");
    ede.sees("Could not keep the edits: ");
    ede.sees("Keep All does so for the 2 unsaved files in Session 1 @ web1.");
    // Both the reason and the file are there in the smallest window.
    ede.resize(SMALL);
    let text = ede.dialog();
    assert!(
        text[1].starts_with("Could not keep the edits: "),
        "{text:?}"
    );
    assert!(text[2].ends_with("/b.txt on web1"), "{text:?}");
    ede.resize(WIDE);
    desk.faults.set(None);
    // A second click as quick as this is none. The first question of this quit had
    // its focus on Cancel, and so have the others.
    ede.sees(">Cancel<");
    ede.click("[Keep All]");
    for _ in 0..3 {
        ede.press(KeyCode::Tab);
    }
    ede.sees(">Keep All<");
    ede.ends_with(KeyCode::Enter);
    desk.remote.server.come_back();
    let mut ede = desk.start();
    ede.goes_to("Session 1 @ web1");
    ede.press(KeyCode::Enter);
    ede.sees("1 mine c.txt");
    ede.has_loaded();
    ede.command(Command::SaveAll);
    ede.sees("Saved 3 files to web1");
    for name in ["a.txt", "b.txt", "c.txt"] {
        let text = fs::read_to_string(desk.remote.path(name)).unwrap();
        assert_eq!(text, format!("mine {name}"));
    }
    ede.quits();
}

/// C6, C12: while the server is away the status row says what Save All waits for,
/// and Escape ends that no more than the waiting of a single save.
#[test]
fn save_all_says_what_it_waits_for() {
    let Some(desk) = Desk::new() else { return };
    for name in ["a.txt", "b.txt"] {
        desk.remote.write(name, name.as_bytes());
    }
    let mut ede = desk.start();
    open(&mut ede, &desk, "a.txt");
    ede.command(Command::SaveAll);
    ede.sees("No unsaved changes in this Session");
    ede.write("mine ");
    ede.address(&format!("ssh://web1{}/b.txt", desk.remote.home()));
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("1 b.txt");
    ede.has_loaded();
    ede.write("mine ");
    ede.lose(&desk);
    ede.sees("Connection to web1 lost");
    ede.command(Command::SaveAll);
    ede.sees("Save All waits for web1: 2 files to go");
    ede.press(KeyCode::Esc);
    desk.remote.server.come_back();
    ede.sees_after_tries("Saved 2 files to web1");
    let read = |name| fs::read_to_string(desk.remote.path(name)).unwrap();
    for name in ["a.txt", "b.txt"] {
        assert_eq!(read(name), format!("mine {name}"));
    }

    // What the tab on screen said before is no news. The list does not come up over
    // another dialog.
    ede.click("a.txt ×");
    ede.sees("1 mine a.txt");
    ede.has_loaded();
    ede.write("more ");
    ede.click("b.txt ×");
    ede.sees("1 mine b.txt");
    ede.has_loaded();
    ede.write("more ");
    ede.command(Command::Save);
    ede.sees("Saved b.txt to web1");
    ede.lose(&desk);
    ede.sees("Connection to web1 lost");
    ede.command(Command::SaveAll);
    ede.sees("Save All waits for web1: 1 file to go");
    fs::write(desk.remote.path("a.txt"), "theirs").unwrap();
    ede.command(Command::Menu);
    ede.sees("Actions");
    desk.remote.server.come_back();
    ede.sees_after_tries("Save All: 0 saved, 1 not saved: a.txt");
    ede.sees("Actions");
    ede.press(KeyCode::Esc);
    ede.has_closed();
    ede.command(Command::Quit);
    ede.asks_about("/a.txt on web1");
    ede.ends_with_click("[Discard]");
    assert_eq!(read("a.txt"), "theirs");
}

/// The keys that were Save for a local file are Save for the next one, whose server
/// is away, too. With the focus on Keep Edits they would be Discard.
#[test]
fn the_same_keys_do_not_discard_the_next_file() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("b.txt", b"b.txt");
    let mut ede = start_with(&desk, WIDE, &["a"]);
    ede.edits(&["a"]);
    open(&mut ede, &desk, "b.txt");
    ede.write("mine ");
    ede.lose(&desk);
    ede.sees("Connection to web1 lost");
    ede.command(Command::Quit);
    ede.asks_about("/a");
    ede.sees(">Cancel<");
    ede.press(KeyCode::Tab);
    ede.sees(">Save<");
    ede.press(KeyCode::Enter);
    ede.asks_about("/b.txt on web1");
    ede.press(KeyCode::Tab);
    ede.sees(">Keep Edits<");
    ede.ends_with(KeyCode::Enter);
    assert_eq!(read(&desk, "a"), "mine a");
    assert_eq!(desk.stored(), 2);
}

/// The same with the files in the other order. The first question begins on Cancel as
/// well, because the second one does.
#[test]
fn the_same_keys_do_not_save_what_is_to_be_discarded() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("b.txt", b"b.txt");
    let mut ede = desk.start();
    open(&mut ede, &desk, "b.txt");
    ede.write("mine ");
    ede.new_session("Docs");
    ede.opens(&desk, "x");
    ede.write("mine ");
    ede.lose(&desk);
    ede.command(Command::Quit);
    ede.asks_about("/b.txt on web1");
    ede.sees("[Keep Edits] [Discard]   >Cancel<");
    for _ in 0..2 {
        ede.press(KeyCode::Tab);
    }
    ede.sees(">Discard<");
    ede.press(KeyCode::Enter);
    ede.asks_about("/x");
    ede.sees(">Cancel<");
    ede.press(KeyCode::Tab);
    ede.press(KeyCode::Tab);
    ede.sees(">Discard<");
    ede.ends_with(KeyCode::Enter);
    assert_eq!(read(&desk, "x"), "x");
}

/// The last question of a quit has no Save All or Keep All. Its text is whole in the
/// smallest window as well.
#[test]
fn a_last_question_is_whole_in_the_smallest_window() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("b.txt", b"b.txt");
    let mut ede = desk.start();
    open(&mut ede, &desk, "b.txt");
    ede.write("mine ");
    ede.command(Command::Quit);
    ede.sees("[Save]       [Discard]   >Cancel<");
    ede.resize(SMALL);
    ede.sees("continuing?");
    ede.resize(WIDE);
    ede.sees("Save your changes before continuing?");
    ede.lose(&desk);
    ede.sees("[Keep Edits] [Discard]   >Cancel<");
    ede.resize(SMALL);
    ede.sees("Keep Edits stores your text here.");
    ede.sees("[Keep Edits] [Discard]");
    ede.resize(WIDE);
    ede.sees("stores your text on this computer until you reconnect the Session.");
    ede.ends_with_click("[Discard]");
}
