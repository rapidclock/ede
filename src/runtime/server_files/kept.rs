//! The questions about edits that are kept when ede is quit, and what is seen of
//! them after that.

use super::{dropped::SECOND, *};
use crate::{document::IoPoint, ssh::files::Step};
use ratatui::style::Color;
use std::{
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
    sync::atomic::AtomicUsize,
};

const SESSION: &str = "Session 1 @ web1";

impl Program {
    /// Give the last answer, after which nothing is drawn.
    #[track_caller]
    pub(super) fn ends_with(self, code: KeyCode) {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        self.keys.send(Input::Key(key)).unwrap();
        self.has_ended();
    }

    /// The lines of the dialog's text.
    #[track_caller]
    fn text(&self) -> Vec<String> {
        let dialog = self.dialog();
        let is_text = |line: &&String| !line.is_empty() && !line.starts_with(['[', '>']);
        let lines = dialog[1..].iter().take_while(is_text);
        lines.cloned().collect()
    }

    /// The rows of the dialog's buttons.
    #[track_caller]
    fn buttons(&self) -> Vec<String> {
        let dialog = self.dialog();
        let rows = dialog[2..dialog.len() - 1].iter().rev();
        let is_row = |line: &&String| line.starts_with(['[', '>']);
        let mut rows: Vec<_> = rows.take_while(is_row).cloned().collect();
        rows.reverse();
        rows
    }

    #[track_caller]
    fn sees_buttons(&self, expected: &[&str]) {
        self.until(&format!("{expected:?}"), |_| {
            self.has_dialog() && self.buttons() == expected
        });
    }

    /// Whether the label with this text is red.
    #[track_caller]
    fn is_red(&self, text: &str) -> bool {
        let (x, y) = self.place(text);
        lock(&self.shown).buffer[(x, y)].fg == Color::Red
    }

    /// Save a tab whose file has changed meanwhile.
    #[track_caller]
    fn save_asks(&mut self) {
        self.command(Command::Save);
        self.sees("Save conflict — work retained");
        // It takes no keys at first: the user can be typing as it comes up.
        thread::sleep(crate::app::late::QUIET);
    }

    /// Count the steps that change something on the server from now on.
    fn writes(&self) -> Arc<AtomicUsize> {
        let count = Arc::<AtomicUsize>::default();
        let counted = count.clone();
        self.hold().files().unwrap().at_each_step(move |step| {
            if matches!(step, Step::Create | Step::Swap) {
                counted.fetch_add(1, Ordering::Relaxed);
            }
            Ok(())
        });
        count
    }
}

impl Desk {
    /// How many files ede's profile has for what it keeps.
    pub(super) fn stored(&self) -> usize {
        let folder = self.root.path().join("state/objects");
        fs::read_dir(folder).map_or(0, Iterator::count)
    }

    /// Edit `app.conf` while its server is away, keep that and quit. The file is
    /// changed while the server is away.
    #[track_caller]
    fn kept(&self, change: impl FnOnce(&Path)) -> PathBuf {
        let conf = self.remote.write("app.conf", b"port = 1\n");
        let mut ede = self.start();
        open(&mut ede, self, "app.conf");
        ede.write("# mine ");
        ede.lose(self);
        ede.command(Command::Quit);
        ede.sees_buttons(&[">Keep Edits< [Discard]   [Cancel]"]);
        ede.ends_with(KeyCode::Enter);
        self.remote.server.come_back();
        change(&conf);
        conf
    }

    /// Start again and bring the edits back.
    #[track_caller]
    fn restored(&self, size: (u16, u16)) -> Program {
        let mut ede = self.start_in(size);
        ede.goes_to(SESSION);
        ede.press(KeyCode::Enter);
        ede.sees("1 # mine port = 1");
        ede.sees("Restored your kept edits to app.conf");
        ede.has_loaded();
        ede
    }
}

fn port_2(path: &Path) {
    fs::write(path, "port = 2222\n").unwrap();
}

/// C6: the question of each tab at Quit, what waits after the next start, and the
/// edits as they come back.
#[test]
fn edits_are_kept_at_quit() {
    let Some(desk) = Desk::new() else { return };
    let notes = desk.remote.write("notes.txt", b"one\n");
    let conf = desk.remote.write("app.conf", b"port = 1\n");
    desk.remote.write("plain.txt", b"plain\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.write("mine ");
    for (name, line) in [("plain.txt", "1 plain"), ("app.conf", "1 port")] {
        ede.address(&format!("ssh://web1{}/{name}", desk.remote.home()));
        ede.press(KeyCode::Enter);
        ede.has_closed();
        ede.sees(line);
        ede.has_loaded();
    }
    ede.write("# mine ");
    ede.lose(&desk);
    ede.command(Command::Quit);
    let rest = [
        "web1 is not connected, so this file cannot be saved now. Keep Edits",
        "stores your text on this computer until you reconnect the Session.",
    ];
    for name in ["notes.txt", "app.conf"] {
        let first = format!("Quit — HOME/{name} on web1");
        ede.until(name, |_| ede.has_dialog() && ede.text()[0] == first);
        assert_eq!(ede.head().0, "Unsaved changes");
        if name == "notes.txt" {
            let all = "Keep All does so for the 2 unsaved files in Session 1 @ web1.";
            assert_eq!(ede.text()[1..], [rest[0], rest[1], all]);
            assert_eq!(
                ede.buttons(),
                [">Keep Edits< [Discard]  [Keep All]  [Cancel]"]
            );
            ede.press(KeyCode::Enter);
        } else {
            assert_eq!(ede.text()[1..], rest);
            for size in [SMALL, WIDE] {
                ede.resize(size);
                let buttons = ede.buttons().join(" ");
                let words: Vec<_> = buttons.split_whitespace().collect();
                let expected = ">Keep Edits< [Discard] [Keep All] [Cancel]";
                assert_eq!(words.join(" "), expected);
            }
        }
    }
    assert_eq!(desk.stored(), 2);
    ede.ends_with(KeyCode::Enter);
    assert_eq!(desk.stored(), 4);
    desk.remote.server.come_back();

    let mut ede = desk.start();
    ede.goes_to(SESSION);
    assert_eq!(
        ede.page(),
        [
            "Not connected to web1.",
            "[Reconnect]",
            "3 Tabs · 2 with kept edits",
            "This Tab has kept edits. Save Copy to This Computer (File menu) writes them to a file \
             here.",
        ]
    );
    ede.sees("* notes.txt");
    ede.sees("* app.conf");
    assert!(!ede.screen().contains("* plain.txt"));
    ede.command(Command::Tabs);
    ede.until("no marks", |_| {
        let is_marked = |line: &String| line.contains("* ");
        ede.has_dialog() && ede.dialog().iter().filter(|line| is_marked(line)).count() == 2
    });
    ede.press(KeyCode::Esc);
    ede.has_closed();
    ede.command(Command::Sessions);
    ede.sees("not connected · 2 kept edits   [Reconnect]");
    assert!(ede.is_dim("not connected · 2 kept edits"));
    ede.click("[Reconnect]");
    // The Tab on screen is loaded soon after, and says so in the place of the first.
    ede.until("nothing says that it is connected", |screen| {
        ["Reconnected Session 1 @ web1", "Restored your kept edits"]
            .iter()
            .any(|text| screen.contains(text))
    });
    ede.press(KeyCode::Esc);
    ede.has_closed();

    // The one on screen first, the other when it is shown.
    ede.sees("1 # mine port = 1");
    ede.sees("Restored your kept edits to app.conf ");
    ede.has_loaded();
    ede.command(Command::Undo);
    ede.sees("1 port = 1");
    ede.command(Command::Redo);
    ede.sees("1 # mine port = 1");
    ede.command(Command::Save);
    ede.sees("Saved app.conf to web1");
    assert_eq!(fs::read(&conf).unwrap(), b"# mine port = 1\n");
    ede.command(Command::NextTab);
    ede.sees("1 mine one");
    ede.sees("Restored your kept edits to notes.txt ");
    ede.has_loaded();
    ede.write("really ");
    ede.command(Command::Save);
    ede.sees("Saved notes.txt to web1");
    assert_eq!(fs::read(&notes).unwrap(), b"really mine one\n");
    ede.until("still stored", |_| desk.stored() == 0);
    ede.quits();
}

/// The question goes with the connection while it is open. A click on what stands
/// there first never meets Discard.
#[test]
fn the_question_at_quit_follows_the_connection() {
    let Some(desk) = Desk::new() else { return };
    let notes = desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.write("mine ");
    let with_save = "[Save]       [Discard]   >Cancel<";
    ede.command(Command::Quit);
    ede.sees_buttons(&[with_save]);
    let place = ede.place("[Discard]");
    ede.lose(&desk);
    ede.sees_buttons(&["[Keep Edits] [Discard]   >Cancel<"]);
    assert_eq!(ede.place("[Discard]"), place);
    ede.press(KeyCode::Esc);
    ede.has_closed();
    ede.command(Command::Quit);
    ede.sees_buttons(&[">Keep Edits< [Discard]   [Cancel]"]);
    desk.remote.server.come_back();
    ede.connections.pass(ede.hold().next_try());
    // The next Enter is for what the user saw: it does not save.
    ede.sees_buttons(&[with_save]);
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("1 mine one");
    assert_eq!(fs::read(&notes).unwrap(), b"one\n");
    assert_eq!(desk.stored(), 0);

    // A tab without a file is kept anyway, and closing one is no Quit.
    ede.lose(&desk);
    ede.command(Command::CloseTab);
    ede.sees_buttons(&["[Save]  [Discard]   >Cancel<"]);
    ede.press(KeyCode::Esc);
    ede.has_closed();
    ede.command(Command::Quit);
    ede.sees_buttons(&[">Keep Edits< [Discard]   [Cancel]"]);
    ede.press(KeyCode::Tab);
    ede.sees_buttons(&["[Keep Edits] >Discard<   [Cancel]"]);
    ede.ends_with(KeyCode::Enter);
    assert_eq!(desk.stored(), 0);
    assert_eq!(fs::read(&notes).unwrap(), b"one\n");
}

/// C12: the question stays, with the reason, when the edits can not be stored.
#[test]
fn the_question_says_why_edits_are_not_kept() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.write("mine ");
    ede.lose(&desk);
    ede.command(Command::Quit);
    ede.sees_buttons(&[">Keep Edits< [Discard]   [Cancel]"]);
    let question = ede.text();
    for _ in 0..2 {
        desk.faults.set(Some(IoPoint::Write));
        ede.press(KeyCode::Enter);
        ede.sees("Could not keep the edits: ");
        let mut text = ede.text();
        let first = text.remove(0);
        assert!(first.contains("No space left on device"), "{first}");
        assert_eq!(text, question);
        assert_eq!(ede.buttons(), [">Keep Edits< [Discard]   [Cancel]"]);
        assert_eq!(desk.stored(), 0);
    }
    ede.press(KeyCode::Esc);
    ede.has_closed();
    ede.sees("1 mine one");
    desk.faults.set(None);
    ede.command(Command::Quit);
    ede.sees_buttons(&[">Keep Edits< [Discard]   [Cancel]"]);
    assert_eq!(ede.text(), question);
    ede.ends_with(KeyCode::Enter);
    assert_eq!(desk.stored(), 2);
}

/// A connection that drops while Quit saves: then the edits can be kept, also when
/// nobody knows whether the save has arrived.
#[test]
fn a_save_at_quit_that_is_cut_off_can_be_kept() {
    for (at, arrives) in [(Step::Write, false), (Step::Confirm, true)] {
        let Some(desk) = Desk::new() else { return };
        let notes = desk.remote.write("notes.txt", b"one\n");
        let mut ede = desk.start();
        open(&mut ede, &desk, "notes.txt");
        ede.write("mine ");
        ede.connections.pass(Duration::ZERO);
        let files = ede.hold().files().unwrap();
        let cut = files.clone();
        files.at_each_step(move |step| {
            if step == at {
                cut.cut();
            }
            Ok(())
        });
        ede.command(Command::Quit);
        ede.sees_buttons(&["[Save]       [Discard]   >Cancel<"]);
        ede.click("[Save]");
        ede.until("not cut", |_| ede.away().is_some());
        desk.remote.server.go();
        // The question about the save began on Cancel, and so does this one.
        ede.sees_buttons(&["[Keep Edits] [Discard]   >Cancel<"]);
        // Until the save has ended, the question about it looks the same.
        ede.sees(if arrives {
            "was cut off."
        } else {
            "waits for web1"
        });
        ede.press(KeyCode::Tab);
        ede.sees(">Keep Edits<");
        ede.ends_with(KeyCode::Enter);
        assert_eq!(desk.stored(), 2, "{at:?}");
        let there = fs::read_to_string(&notes).unwrap();
        assert_eq!(
            there,
            if arrives { "mine one\n" } else { "one\n" },
            "{at:?}"
        );
        desk.remote.server.come_back();

        let mut ede = desk.start();
        ede.goes_to(SESSION);
        ede.press(KeyCode::Enter);
        ede.sees("1 mine one");
        if arrives {
            ede.sees("notes.txt on web1 already has your kept edits");
            ede.until("still stored", |_| desk.stored() == 0);
            assert!(!ede.screen().contains("* notes.txt"));
        } else {
            ede.sees("Restored your kept edits to notes.txt ");
        }
    }
}

/// C9: closing a tab whose edits are kept asks first. Its text can go to a file
/// on this computer, without the server.
#[test]
fn closing_a_tab_with_kept_edits_asks() {
    let Some(desk) = Desk::new() else { return };
    desk.kept(|_| ());
    desk.remote.server.go();
    let logins = desk.remote.server.logins();
    let mut ede = desk.start();
    ede.goes_to(SESSION);
    let asks = |ede: &mut Program| {
        ede.command(Command::CloseTab);
        ede.sees("This Tab has kept edits that are not on web1. Discard them?");
    };
    asks(&mut ede);
    assert_eq!(ede.head(), ("Kept edits".into(), "Close — app.conf".into()));
    let buttons = "[Save Copy to This Computer…] [Discard]   >Cancel<";
    assert_eq!(ede.buttons(), [buttons]);
    ede.resize(SMALL);
    let two = ["[Save Copy to This Computer…]", "[Discard]   >Cancel<"];
    assert_eq!(ede.buttons(), two);
    let question = "Close — app.conf This Tab has kept edits that are not on web1. Discard them?";
    assert_eq!(ede.text().join(" "), question);
    ede.resize(WIDE);
    for code in [KeyCode::Enter, KeyCode::Esc] {
        asks(&mut ede);
        ede.press(code);
        ede.has_closed();
        assert_eq!(desk.stored(), 2, "{code:?}");
    }

    // The choice of a file leads back to the question, with and without one.
    asks(&mut ede);
    ede.click("[Save Copy to This Computer…]");
    ede.sees("On this computer. The Tab stays where it is.");
    ede.press(KeyCode::Esc);
    ede.sees_buttons(&[buttons]);
    assert_eq!(ede.text().len(), 2, "{:?}", ede.text());
    ede.click("[Save Copy to This Computer…]");
    ede.sees("On this computer. The Tab stays where it is.");
    ede.write("app.conf");
    ede.press(KeyCode::Enter);
    ede.sees_buttons(&[buttons]);
    ede.sees("Saved a copy of app.conf to ");
    let copy = desk.here().join("app.conf");
    assert_eq!(fs::read(&copy).unwrap(), b"# mine port = 1\n");
    assert_eq!(desk.stored(), 2);

    // Nothing is written over.
    ede.click("[Save Copy to This Computer…]");
    ede.sees("On this computer. The Tab stays where it is.");
    ede.write("app.conf");
    ede.press(KeyCode::Enter);
    ede.sees("app.conf: Destination exists. Enter a new name");
    ede.press(KeyCode::Esc);
    ede.sees_buttons(&[buttons]);
    ede.click("[Discard]");
    ede.has_closed();
    ede.sees("0 Tabs");
    ede.until("still stored", |_| desk.stored() == 0);
    assert_eq!(desk.remote.server.logins(), logins);
}

/// A text without a file can not be saved on a server that is not connected, so
/// the question at its close offers what works: a copy here, or its end.
#[test]
fn closing_an_untitled_tab_without_a_connection_offers_a_copy() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("plain.txt", b"plain\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "plain.txt");
    ede.command(Command::New);
    ede.write("draft");
    ede.quits();
    desk.remote.server.go();
    let logins = desk.remote.server.logins();

    let mut ede = desk.start();
    ede.goes_to(SESSION);
    ede.sees("Not connected to web1.");
    let asks = |ede: &mut Program| {
        ede.command(Command::CloseTab);
        ede.sees("web1 is not connected, so this text cannot be saved there. Discard it?");
    };
    asks(&mut ede);
    let head = ("Unsaved changes".into(), "Close — Untitled 1".into());
    assert_eq!(ede.head(), head);
    let buttons = "[Save Copy to This Computer…] [Discard]   >Cancel<";
    assert_eq!(ede.buttons(), [buttons]);
    ede.press(KeyCode::Enter);
    ede.has_closed();

    asks(&mut ede);
    ede.click("[Save Copy to This Computer…]");
    ede.sees("On this computer. The Tab stays where it is.");
    ede.write("draft.txt");
    ede.press(KeyCode::Enter);
    ede.sees_buttons(&[buttons]);
    ede.sees("Saved a copy of Untitled 1 to ");
    assert_eq!(fs::read(desk.here().join("draft.txt")).unwrap(), b"draft");
    ede.click("[Discard]");
    ede.has_closed();
    ede.sees("1 Tab");
    assert!(!ede.screen().contains("Untitled 1"), "{}", ede.screen());
    assert_eq!(desk.remote.server.logins(), logins);
}

/// C9: the File menu has the way to the stored text while the session is not
/// connected, and only for a tab whose text is stored.
#[test]
fn the_file_menu_copies_what_is_stored() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("plain.txt", b"plain\n");
    desk.remote.write("app.conf", b"port = 1\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "plain.txt");
    ede.command(Command::New);
    ede.write("draft");
    ede.address(&format!("ssh://web1{}/app.conf", desk.remote.home()));
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("1 port");
    ede.has_loaded();
    ede.write("# mine ");
    ede.lose(&desk);
    ede.command(Command::Quit);
    ede.sees_buttons(&[">Keep Edits< [Discard]   [Cancel]"]);
    ede.ends_with(KeyCode::Enter);

    let logins = desk.remote.server.logins();
    let mut ede = desk.start();
    ede.goes_to(SESSION);
    let name = "Save Copy to This Computer";
    // Select it in the menu, and say whether it is offered.
    let select = |ede: &mut Program| {
        ede.command(Command::Menu);
        ede.press(KeyCode::Right);
        for _ in 0..30 {
            // The last line names the selected command.
            let last = ede.dialog().iter().rev().nth(1).unwrap().clone();
            if last.contains(name) {
                return !last.contains("(disabled)");
            }
            ede.press(KeyCode::Down);
        }
        panic!("no {name}:\n{}", ede.screen());
    };
    for (shown, text) in [
        ("This Tab has kept edits.", Some("# mine port = 1\n")),
        ("Not connected to web1.", None),
        ("Not connected to web1.", Some("draft")),
    ] {
        ede.sees(shown);
        assert_eq!(select(&mut ede), text.is_some(), "{}", ede.screen());
        if let Some(text) = text {
            ede.press(KeyCode::Enter);
            ede.sees("On this computer. The Tab stays where it is.");
            let file = format!("{}.txt", text.len());
            ede.write(&file);
            ede.press(KeyCode::Enter);
            ede.has_closed();
            ede.sees("Saved a copy of ");
            assert_eq!(fs::read_to_string(desk.here().join(file)).unwrap(), text);
        } else {
            ede.press(KeyCode::Esc);
            ede.has_closed();
        }
        ede.command(Command::NextTab);
    }
    assert_eq!(desk.stored(), 3);
    assert_eq!(desk.remote.server.logins(), logins);
}

/// C9: Close Session counts them, and discards them.
#[test]
fn a_session_is_closed_with_its_kept_edits() {
    let Some(desk) = Desk::new() else { return };
    let conf = desk.kept(|_| ());
    let mut ede = desk.start();
    ede.goes_to(SESSION);
    ede.command(Command::Sessions);
    ede.sees("not connected · 1 kept edit ");
    ede.click("[Close Session]");
    ede.sees("1 Tab has kept edits that are not on web1. Closing discards them.");
    ede.press(KeyCode::Esc);
    ede.until("not back", |_| !ede.screen().contains("Closing discards"));
    assert_eq!(desk.stored(), 2);
    ede.command(Command::Sessions);
    ede.sees("[Close Session]");
    ede.click("[Close Session]");
    ede.sees("[Confirm]");
    ede.click("[Confirm]");
    ede.has_closed();
    ede.until("still stored", |_| desk.stored() == 0);
    assert_eq!(fs::read(&conf).unwrap(), b"port = 1\n");
}

/// C18: the warning as it is drawn. It opens with the focus on Keep Editing each
/// time.
#[test]
fn the_warning_before_a_changed_file_is_replaced() {
    let Some(desk) = Desk::new() else { return };
    let conf = desk.kept(port_2);
    let mut ede = desk.restored(WIDE);
    ede.sees("Restored your kept edits to app.conf. The file changed on web1 meanwhile, Save");
    let now = || {
        let changed = fs::metadata(&conf).unwrap().modified().unwrap();
        let time = crate::clock::date_minute(changed);
        let len = fs::metadata(&conf).unwrap().len();
        format!("On web1 now: {len} bytes, changed {time}.")
    };
    let rest = [
        "Your edits are still in this Tab. Overwrite puts your text over the",
        "file. The change made meanwhile is lost.",
    ];
    let first = "app.conf changed on web1 while your edits were kept.";
    let buttons = ">Keep Editing< [Open Saved Version] [Save As] [Overwrite]";
    ede.save_asks();
    assert_eq!(ede.text(), [first, &now(), rest[0], rest[1]]);
    assert_eq!(ede.buttons(), [buttons]);
    assert!(ede.is_red("Overwrite]") && !ede.is_red("Save As]"));
    let below = "[Open Saved Version] [Save As] [Overwrite]";
    ede.resize(NARROW);
    assert_eq!(ede.buttons(), [">Keep Editing<", below]);
    assert!(ede.is_red("Overwrite]"));
    ede.resize(SMALL);
    let below = "[Open Saved] [Save As] [Overwrite]";
    assert_eq!(ede.buttons(), [">Keep Editing<", below]);
    // The whole text has no room there. What Overwrite does is still said.
    let text = ede.text().join(" ");
    let expected = "app.conf changed on web1. Overwrite loses that change. Now: ";
    let now_there = now().replace("On web1 now: ", "");
    assert_eq!(text, format!("{expected}{now_there}"));
    ede.resize(WIDE);

    // Enter and Escape edit on, wherever the focus was the last time.
    for code in [KeyCode::Enter, KeyCode::Esc] {
        for _ in 0..3 {
            ede.press(KeyCode::Tab);
        }
        assert!(ede.buttons()[0].ends_with(">Overwrite<"));
        ede.press(KeyCode::Esc);
        ede.has_closed();
        ede.save_asks();
        assert_eq!(ede.buttons(), [buttons]);
        ede.press(code);
        ede.has_closed();
        ede.save_asks();
    }
    ede.press(KeyCode::Esc);
    ede.has_closed();
    assert_eq!(fs::read(&conf).unwrap(), b"port = 2222\n");

    // Changed once more: this version has not been told yet.
    fs::write(&conf, "x".repeat(1204)).unwrap();
    ede.save_asks();
    let text = ede.text();
    assert_eq!(text[0], "app.conf changed again on web1.");
    assert_eq!(text[1], now().replace("1204", "1,204"));
    assert_eq!(text[2..], rest);
    assert_eq!(ede.buttons(), [buttons]);
    ede.press(KeyCode::Esc);
}

/// C18: Overwrite acts on a click, and on Enter or Space with the focus on it.
#[test]
fn overwrite_is_a_button_to_press() {
    for by in [None, Some(KeyCode::Enter), Some(KeyCode::Char(' '))] {
        let Some(desk) = Desk::new() else { return };
        let conf = desk.kept(port_2);
        let mut ede = desk.restored(WIDE);
        ede.save_asks();
        match by {
            None => ede.click("[Overwrite]"),
            Some(code) => {
                ede.press(KeyCode::BackTab);
                ede.press(code);
            }
        }
        ede.has_closed();
        ede.sees("Saved app.conf to web1 over the changed file");
        assert_eq!(fs::read(&conf).unwrap(), b"# mine port = 1\n", "{by:?}");
        ede.until("still stored", |_| desk.stored() == 0);
        // From now on it is a file like any other.
        ede.write("x");
        port_2(&conf);
        ede.save_asks();
        let three = ">Keep Editing< [Open Saved Version] [Save As]";
        assert_eq!(ede.buttons(), [three]);
        ede.press(KeyCode::Esc);
    }
}

/// C18: no single key replaces the file, whichever it is, and Save held down does
/// not either.
#[test]
fn no_key_alone_replaces_a_changed_file() {
    let Some(desk) = Desk::new() else { return };
    let conf = desk.kept(port_2);
    let mut ede = desk.restored(WIDE);
    let writes = ede.writes();
    let mut keys = vec![
        KeyCode::Backspace,
        KeyCode::Enter,
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::Tab,
        KeyCode::BackTab,
        KeyCode::Delete,
        KeyCode::Insert,
        KeyCode::Esc,
        KeyCode::Null,
        KeyCode::Menu,
    ];
    keys.extend((1..=12).map(KeyCode::F));
    keys.extend((' '..='~').map(KeyCode::Char));
    let modifiers = [
        KeyModifiers::NONE,
        KeyModifiers::SHIFT,
        KeyModifiers::CONTROL,
        KeyModifiers::ALT,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        KeyModifiers::SUPER,
    ];
    ede.save_asks();
    let fresh = ede.dialog();
    for modifiers in modifiers {
        for &code in &keys {
            ede.give(Input::Key(KeyEvent::new(code, modifiers)));
            // Whatever that opened is closed again.
            while ede.dialog_or_none().is_some_and(|dialog| dialog != fresh) {
                ede.press(KeyCode::Esc);
            }
            if !ede.has_dialog() {
                ede.save_asks();
            }
            ede.until("not fresh", |_| ede.dialog() == fresh);
        }
    }
    ede.press(KeyCode::Esc);
    ede.has_closed();
    for _ in 0..50 {
        ede.command(Command::Save);
    }
    ede.sees("[Overwrite]");
    assert_eq!(writes.load(Ordering::Relaxed), 0);
    assert_eq!(fs::read(&conf).unwrap(), b"port = 2222\n");
    ede.press(KeyCode::Esc);
    ede.has_closed();
    ede.sees("1 # mine port = 1");
}

/// C18: Save at Quit asks as well, and the quit stops.
#[test]
fn quit_stops_at_the_warning() {
    let Some(desk) = Desk::new() else { return };
    let conf = desk.kept(port_2);
    let mut ede = desk.restored(WIDE);
    ede.command(Command::Quit);
    ede.sees_buttons(&["[Save]       [Discard]   >Cancel<"]);
    ede.click("[Save]");
    ede.sees_buttons(&[">Keep Editing< [Open Saved Version] [Save As] [Overwrite]"]);
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("1 # mine port = 1");
    assert_eq!(fs::read(&conf).unwrap(), b"port = 2222\n");
    // The user gives them up then.
    ede.command(Command::Quit);
    ede.sees("[Discard]");
    ede.press(KeyCode::Tab);
    ede.press(KeyCode::Tab);
    ede.sees_buttons(&["[Save]       >Discard<   [Cancel]"]);
    ede.ends_with(KeyCode::Enter);
    assert_eq!(desk.stored(), 0);
    assert_eq!(fs::read(&conf).unwrap(), b"port = 2222\n");
}

/// C18: what is there now can not be replaced. The dialog says why, and has no
/// button for it.
#[test]
fn a_warning_without_overwrite() {
    let Some(desk) = Desk::new() else { return };
    let conf = desk.kept(|conf| fs::remove_file(conf).unwrap());
    let mut ede = desk.restored(WIDE);
    ede.sees("The file is gone from web1, Save As writes it");
    let other = desk.remote.write("other.conf", b"other\n");
    let mut cases = vec![
        ("app.conf is gone from web1.", None),
        (
            "app.conf on web1 is not a regular file any more.",
            Some((|conf, _| fs::create_dir(conf).unwrap()) as fn(&Path, &Path)),
        ),
        (
            "The link app.conf on web1 leads elsewhere now.",
            Some(|conf, other| std::os::unix::fs::symlink(other, conf).unwrap()),
        ),
    ];
    // Nothing is closed to root.
    if fs::metadata(&other).unwrap().uid() != 0 {
        cases.push((
            "app.conf on web1 could not be read: ",
            Some(|conf, _| {
                fs::write(conf, "closed\n").unwrap();
                fs::set_permissions(conf, fs::Permissions::from_mode(0o0)).unwrap();
            }),
        ));
    }
    for (first, change) in cases {
        if let Some(change) = change {
            let _ = fs::remove_dir(&conf);
            let _ = fs::remove_file(&conf);
            change(&conf, &other);
        }
        ede.save_asks();
        let text = ede.text();
        assert!(text[0].starts_with(first), "{text:?}");
        assert_eq!(
            text[1..].join(" "),
            "Your edits are still in this Tab. Save As writes them to a file on web1."
        );
        let three = ">Keep Editing< [Open Saved Version] [Save As]";
        assert_eq!(ede.buttons(), [three], "{first}");
        ede.press(KeyCode::Enter);
        ede.has_closed();
    }
    // A file is there again: this can be replaced.
    let _ = fs::remove_file(&conf);
    port_2(&conf);
    ede.save_asks();
    assert_eq!(
        ede.text()[0],
        "app.conf changed on web1 while your edits were kept."
    );
    ede.sees_buttons(&[">Keep Editing< [Open Saved Version] [Save As] [Overwrite]"]);
    ede.press(KeyCode::Esc);
    ede.has_closed();
    assert_eq!(fs::read(&other).unwrap(), b"other\n");

    // Save As from the dialog writes the file, and the edits are not kept any more.
    fs::remove_file(&conf).unwrap();
    ede.save_asks();
    ede.click("[Save As]");
    ede.sees("other.conf");
    ede.write("app.conf");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.until("not written", |_| conf.exists());
    ede.until("still stored", |_| desk.stored() == 0);
    ede.sees("Copy saved; original reloaded");
    assert_eq!(fs::read(&conf).unwrap(), b"# mine port = 1\n");
    ede.quits();
}

/// The server is away when Overwrite is pressed: it is not made later.
#[test]
fn overwrite_does_not_wait_for_the_server() {
    let Some(desk) = Desk::new() else { return };
    let conf = desk.kept(port_2);
    let mut ede = desk.restored(WIDE);
    ede.save_asks();
    ede.lose(&desk);
    ede.click("[Overwrite]");
    ede.sees("Overwrite of app.conf did not happen: web1 is not connected. Save again");
    desk.remote.server.come_back();
    ede.connections.pass(ede.hold().next_try());
    ede.sees("[Session 1 @ web1] ");
    let writes = ede.writes();
    ede.connections.pass(120 * SECOND);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(writes.load(Ordering::Relaxed), 0);
    assert_eq!(fs::read(&conf).unwrap(), b"port = 2222\n");
    assert_eq!(desk.stored(), 2);
    ede.save_asks();
    ede.click("[Overwrite]");
    ede.sees("Saved app.conf to web1 over the changed file");
    assert_eq!(fs::read(&conf).unwrap(), b"# mine port = 1\n");
}

/// In the smallest terminal long names of the file and of the server leave room for
/// what is asked.
#[test]
fn long_names_leave_room_for_the_question() {
    let Some(desk) = Desk::new() else { return };
    let (server, name) = (
        "production-web-frontend-01",
        "a-quite-long-name-of-a-configuration-file.conf",
    );
    let config = desk.root.path().join("config/config.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(&config, text.replace("web1", server)).unwrap();
    let conf = desk.remote.write(name, b"port = 1\n");
    let mut ede = desk.start();
    ede.command(Command::OpenUrl);
    ede.sees("ede target");
    ede.write(&format!("ssh://{server}{}", conf.display()));
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("1 port");
    ede.has_loaded();
    ede.write("# mine ");
    desk.remote.server.go();
    ede.sees("reconnecting");
    ede.command(Command::Quit);
    ede.sees_buttons(&[">Keep Edits< [Discard]   [Cancel]"]);
    ede.ends_with(KeyCode::Enter);
    desk.remote.server.come_back();
    port_2(&conf);

    let mut ede = desk.start();
    ede.command(Command::Sessions);
    ede.sees("Session 1");
    ede.click("  Session 1");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("Not connected to");
    ede.resize(SMALL);
    ede.command(Command::CloseTab);
    ede.sees("Discard");
    let expected = [
        "Close — a-quite-long-name-of-a-co…",
        "This Tab has kept edits that are",
        "not on production-web-frontend-01.",
        "Discard them?",
    ];
    assert_eq!(ede.text(), expected);
    ede.press(KeyCode::Esc);
    ede.has_closed();
    ede.press(KeyCode::Enter);
    ede.sees("1 # mine");
    ede.has_loaded();
    ede.save_asks();
    let text = ede.text();
    let expected = [
        "a-quite-lo… changed on productio….",
        "Overwrite loses that change.",
        "Now: 12 bytes, changed",
    ];
    assert_eq!(text.len(), 4, "{text:?}");
    assert_eq!(text[..2], expected[..2]);
    assert!(text[2..].join(" ").starts_with(expected[2]), "{text:?}");
    // The names have what room there is.
    ede.resize((60, 8));
    let expected = "a-quite-long-n… changed on production-web-frontend-01.";
    assert_eq!(ede.text()[0], expected);
}
