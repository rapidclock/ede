//! What the window shows of a connection that dropped.

use super::*;
use crate::ssh::{
    address::{Kind, Server},
    connections::{Away, Hold},
    files::Step,
};

pub(super) const SECOND: Duration = Duration::from_secs(1);

fn web1() -> Server {
    Server::picked("web1", Kind::Target)
}

impl Program {
    pub(super) fn hold(&self) -> Hold {
        self.connections.hold(&web1())
    }

    pub(super) fn away(&self) -> Option<Away> {
        self.connections.away(&web1())
    }

    /// The server goes away. Time stands still from now on.
    #[track_caller]
    pub(super) fn lose(&self, desk: &Desk) {
        self.connections.pass(Duration::ZERO);
        desk.remote.server.go();
        self.tries_later();
    }

    /// The server is back: the next tries come at once, until this is there. One
    /// that has begun before can fail or not.
    #[track_caller]
    pub(super) fn sees_after_tries(&self, text: &str) {
        self.until(text, |_| {
            self.tries_now();
            self.screen().contains(text)
        });
    }

    /// The time for the next try comes, if one is due.
    pub(super) fn tries_now(&self) {
        if let Some(Away::Reconnecting {
            next: Some(next), ..
        }) = self.away()
        {
            self.connections.pass(next);
        }
    }

    /// No try is on its way.
    #[track_caller]
    pub(super) fn tries_later(&self) {
        self.until("not lost", |_| {
            matches!(self.away(), Some(Away::Reconnecting { next: Some(_), .. }))
        });
    }
}

/// What the pane shows of the session on the server, without the marker.
#[track_caller]
fn row(ede: &Program) -> String {
    let dialog = ede.dialog();
    let row = dialog.iter().find(|line| line.contains("@ web1"));
    let row = row.unwrap_or_else(|| panic!("no session:\n{}", ede.screen()));
    // A button with the focus looks different.
    row[2..].replace(">Reconnect<", "[Reconnect]")
}

/// Wait for this row in the pane.
#[track_caller]
fn sees_row(ede: &Program, expected: &str) {
    ede.until(expected, |_| ede.has_dialog() && row(ede) == expected);
}

/// The name of a session with its state, what goes on, and the button at the end
/// of the row.
fn wide(state: &str, text: &str) -> String {
    let start = format!("Session 1 @ web1 ({state})  {text}");
    let width = 68 - "[Reconnect]".len();
    format!("{start:<width$}[Reconnect]")
}

/// C15: each state has its word behind the name of the session, and its row in
/// the Sessions pane.
#[test]
fn the_window_says_how_a_connection_stands() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.sees("[Session 1 @ web1] ");
    ede.lose(&desk);
    ede.sees("[Session 1 @ web1 (reconnecting)] ");
    ede.sees("Connection to web1 lost: the server closed the connection. Reconnecting…");
    ede.command(Command::Sessions);
    // The whole text has no room beside the button.
    sees_row(&ede, &wide("reconnecting", "next try in 1 s"));
    ede.connections.pass(400 * SECOND / 1000);
    sees_row(&ede, &wide("reconnecting", "next try in 1 s"));
    for _ in 0..5 {
        ede.connections.pass(ede.hold().next_try());
    }
    assert_eq!(ede.hold().next_try(), 30 * SECOND);
    ede.connections.pass(SECOND);
    sees_row(&ede, &wide("reconnecting", "next try in 29 s"));

    // The user does not wait for that, by the mouse and by the keys.
    ede.click("[Reconnect]");
    sees_row(&ede, &wide("reconnecting", "next try in 1 s"));
    ede.connections.pass(ede.hold().next_try());
    ede.hold().away();
    ede.press(KeyCode::Esc);
    ede.has_closed();
    ede.command(Command::Sessions);
    sees_row(&ede, &wide("reconnecting", "next try in 2 s"));
    ede.press(KeyCode::Tab);
    ede.press(KeyCode::Enter);
    sees_row(&ede, &wide("reconnecting", "next try in 1 s"));

    while let Away::Reconnecting { next, .. } = ede.hold().away() {
        ede.connections.pass(next.unwrap());
    }
    sees_row(&ede, &wide("paused", "no connection for 1 hour"));
    ede.sees("No connection to web1 for 1 hour. ede stopped trying; use Reconnect.");

    let known = desk.remote.fixture.home.join("known");
    fs::write(&known, "").unwrap();
    desk.remote.server.come_back();
    // The button still has the focus.
    ede.press(KeyCode::Enter);
    ede.sees("The authenticity of host");
    ede.press(KeyCode::Esc);
    sees_row(&ede, &wide("needs you", "the login was cancelled"));
    ede.sees("Login to web1 cancelled");
    ede.press(KeyCode::Esc);
    ede.has_closed();
    ede.sees("[Session 1 @ web1 (needs you)] ");

    ede.command(Command::ReconnectServer);
    ede.sees("The authenticity of host");
    ede.click("[Accept and Connect]");
    ede.has_closed();
    ede.sees("Reconnected to web1 after 6");
    ede.sees("[Session 1 @ web1] ");
    ede.command(Command::Sessions);
    sees_row(&ede, "Session 1 @ web1");
    ede.press(KeyCode::Esc);

    ede.command(Command::DisconnectServer);
    ede.sees("Disconnected from web1");
    ede.sees("[Session 1 @ web1 (disconnected)] ");
    ede.command(Command::Sessions);
    sees_row(&ede, &wide("disconnected", "disconnected by you"));
    ede.click("[Reconnect]");
    sees_row(&ede, "Session 1 @ web1");
    ede.sees("Reconnected to web1 ");
}

/// C15: with little room the state and the button stay.
#[test]
fn the_state_has_room_in_a_small_window() {
    for size in [NARROW, SMALL] {
        let Some(desk) = Desk::new() else { return };
        let notes = desk.remote.write("notes.txt", b"one\n");
        let mut ede = desk.start_in(size);
        ede.command(Command::OpenUrl);
        ede.until("no dialog", |_| ede.has_dialog());
        ede.write(&format!("ssh://web1{}", notes.display()));
        ede.press(KeyCode::Enter);
        ede.has_closed();
        ede.sees("1 one");
        ede.lose(&desk);
        ede.command(Command::Sessions);
        ede.sees("[Reconnect]");
        let (width, expected) = match size {
            NARROW => (52, " @ web1 (reconnecting)  next t… [Reconnect]"),
            _ => (32, " @ web1 (r… [Reconnect]"),
        };
        let row = row(&ede);
        assert!(row.ends_with(expected), "{row}");
        assert_eq!(row.chars().count(), width);
        desk.remote.server.come_back();
        ede.click("[Reconnect]");
        ede.until("not back", |screen| !screen.contains("[Reconnect]"));
    }
}

/// C15: the commands do what they can, and say why they can not do more.
#[test]
fn disconnect_and_reconnect_are_in_the_menu() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    let offered = |ede: &mut Program| {
        ede.command(Command::Menu);
        ede.click("Sessions    ");
        ede.sees("Reconnect to Server");
        let names = ["Disconnect from Server", "Reconnect to Server"];
        let offered = names.map(|name| {
            ede.press(KeyCode::Right);
            for _ in 0..20 {
                // The last line names the selected command.
                let last = ede.dialog().iter().rev().nth(1).unwrap().trim().to_owned();
                if last.contains(name) {
                    return !last.contains("(disabled)");
                }
                ede.press(KeyCode::Down);
            }
            panic!("no {name}:\n{}", ede.screen());
        });
        ede.press(KeyCode::Esc);
        offered
    };
    assert_eq!(offered(&mut ede), [false, false]);
    for command in [Command::DisconnectServer, Command::ReconnectServer] {
        ede.command(command);
        ede.sees("This Session is not on a server");
        ede.press(KeyCode::Right);
    }
    open(&mut ede, &desk, "notes.txt");
    assert_eq!(offered(&mut ede), [true, false]);
    ede.command(Command::ReconnectServer);
    ede.sees("Connected to web1");
    ede.lose(&desk);
    assert_eq!(offered(&mut ede), [true, true]);
    ede.command(Command::DisconnectServer);
    ede.sees("Disconnected from web1");
    assert_eq!(offered(&mut ede), [false, true]);
    ede.command(Command::DisconnectServer);
    ede.sees("Not connected to web1");
}

/// C15: nobody waits for a server to quit. Then the edits of a file there can only
/// be kept here or given up. A tab that closes can leave its save waiting.
#[test]
fn quit_offers_no_save_without_the_server() {
    let Some(desk) = Desk::new() else { return };
    let notes = desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.write("new ");
    ede.command(Command::Quit);
    ede.sees("[Discard]");
    assert!(ede.screen().contains("Save"), "{}", ede.screen());
    ede.press(KeyCode::Esc);
    ede.lose(&desk);

    ede.command(Command::Quit);
    ede.sees("[Discard]");
    let dialog = ede.dialog();
    assert_eq!(dialog[1], "Quit — HOME/notes.txt on web1");
    assert!(
        dialog[2].starts_with("web1 is not connected, so this file cannot be saved now."),
        "{dialog:?}"
    );
    assert!(
        ede.screen().contains(">Keep Edits< [Discard]   [Cancel]"),
        "{}",
        ede.screen()
    );
    assert!(!dialog.concat().contains("[Save"));
    // The key of Save does nothing either.
    ede.press(KeyCode::Char('s'));
    ede.sees(">Keep Edits< [Discard]   [Cancel]");
    // It is there again while the question is open.
    desk.remote.server.come_back();
    ede.connections.pass(ede.hold().next_try());
    ede.sees("[Save]");
    ede.press(KeyCode::Esc);
    ede.has_closed();

    ede.lose(&desk);
    ede.command(Command::CloseTab);
    ede.sees("[Discard]");
    assert_eq!(
        ede.dialog()[2],
        "web1 is not connected, so Save waits until it is."
    );
    ede.press(KeyCode::Esc);
    // A save that waits is no reason to stay, and it is asked about too.
    ede.command(Command::Save);
    ede.sees("Save of notes.txt waits for web1");
    ede.command(Command::Quit);
    ede.sees("web1 is not connected, so this file cannot be saved now.");
    // Nothing is drawn after this.
    let place = ede.place("[Discard]");
    for kind in [MouseEventKind::Down, MouseEventKind::Up] {
        let click = MouseEvent {
            kind: kind(MouseButton::Left),
            column: place.0,
            row: place.1,
            modifiers: KeyModifiers::NONE,
        };
        ede.keys.send(Input::Pointer(click)).unwrap();
    }
    let end = deadline();
    while !ede.thread.as_ref().is_some_and(JoinHandle::is_finished) {
        assert!(Instant::now() < end, "{}", ede.screen());
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(fs::read(&notes).unwrap(), b"one\n");
}

/// C6: ede asks nothing by itself, and takes no key away from the text. Then
/// Reconnect asks.
#[test]
fn typing_goes_on_while_a_login_needs_the_user() {
    let Some(desk) = Desk::new() else { return };
    let notes = desk.remote.write("notes.txt", b"\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    let text = "what the user types arrives";
    let mut typed = text.chars();
    let mut some = |ede: &mut Program, count: usize| {
        for ch in typed.by_ref().take(count) {
            ede.press(KeyCode::Char(ch));
            assert!(!ede.has_dialog(), "{}", ede.screen());
        }
    };
    some(&mut ede, 5);
    ede.lose(&desk);
    some(&mut ede, 5);
    // Typing began a try. That has to fail before the server is there again.
    ede.hold().away();
    let known = desk.remote.fixture.home.join("known");
    fs::write(&known, "").unwrap();
    desk.remote.server.come_back();
    // The first try after that needs the user.
    let mut tries = 0;
    while let Away::Reconnecting { next, .. } = ede.hold().away() {
        ede.connections.pass(next.unwrap());
        some(&mut ede, 1);
        tries += 1;
    }
    assert_eq!(tries, 1);
    ede.sees("web1 needs you: ssh does not know the server yet. Use Reconnect.");
    some(&mut ede, 5);
    ede.sees("[Session 1 @ web1 (needs you)] ");
    ede.connections.pass(3600 * SECOND);
    some(&mut ede, 100);
    ede.sees(&format!("1 {text}"));
    assert!(!ede.has_dialog());

    ede.command(Command::Save);
    ede.sees("Save of notes.txt waits for web1. Use Reconnect.");
    ede.command(Command::ReconnectServer);
    ede.sees("The authenticity of host");
    ede.click("[Accept and Connect]");
    ede.has_closed();
    ede.sees("Saved notes.txt to web1");
    assert_eq!(fs::read_to_string(&notes).unwrap(), format!("{text}\n"));

    // A key that changed is told in the same way, with all that ssh says.
    desk.remote.server.replace_host_key();
    ede.connections.pass(60 * SECOND);
    ede.lose(&desk);
    desk.remote.server.come_back();
    ede.connections.pass(ede.hold().next_try());
    ede.sees("web1 needs you: the server's key changed. Use Reconnect.");
    assert!(!ede.has_dialog());
    ede.command(Command::ReconnectServer);
    ede.until("nothing told", |_| ede.has_dialog());
    ede.sees("SSH: web1 · Server key changed");
}

/// C10: the dialogs wait for the server and go on with it. Closing one is
/// always possible.
#[test]
fn the_dialogs_wait_for_the_server() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    desk.remote.write("other.txt", b"other\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    for command in [Command::OpenUrl, Command::SaveAs] {
        ede.lose(&desk);
        ede.command(command);
        ede.sees("Waiting for web1…");
        ede.press(KeyCode::Esc);
        ede.has_closed();
        ede.command(command);
        ede.sees("Waiting for web1…");
        desk.remote.server.come_back();
        ede.sees_after_tries("other.txt");
        ede.press(KeyCode::Esc);
        ede.has_closed();
        ede.connections.pass(60 * SECOND);
    }
    // A list that was cut off comes after all, and so does a file.
    ede.command(Command::OpenUrl);
    ede.sees("other.txt");
    ede.press(KeyCode::Down);
    ede.until("not selected", |_| ede.row("Path").ends_with("/other.txt"));
    ede.lose(&desk);
    ede.press(KeyCode::Enter);
    ede.sees("Waiting for web1…");
    desk.remote.server.come_back();
    ede.sees_after_tries("1 other");
    ede.has_closed();

    // Only the user can go on: the dialog says so, and has the way.
    ede.connections.pass(60 * SECOND);
    ede.lose(&desk);
    ede.command(Command::OpenUrl);
    ede.sees("Waiting for web1…");
    fs::write(desk.remote.fixture.home.join("known"), "").unwrap();
    desk.remote.server.come_back();
    ede.sees_after_tries("Waiting for web1. Use Reconnect.");
    ede.click("[Change]");
    ede.sees("ede target");
    ede.press(KeyCode::Enter);
    ede.sees("The authenticity of host");
    ede.click("[Accept and Connect]");
    ede.sees("notes.txt");
}

/// C3: a server that does not answer any more is noticed after the time of the
/// settings, and the window answers all the while.
#[test]
fn a_silent_server_holds_up_no_key() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"\n");
    desk.configure("[ssh]\ndrop_silent_after_seconds = 6\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    desk.remote.server.freeze();
    let start = Instant::now();
    let mut waits = Vec::new();
    while ede.away().is_none() {
        assert!(start.elapsed() < 20 * SECOND, "{}", ede.screen());
        let key = Instant::now();
        ede.press(KeyCode::Char('x'));
        waits.push(key.elapsed());
        thread::sleep(Duration::from_millis(20));
    }
    let took = start.elapsed();
    assert!((5..=9).contains(&took.as_secs()), "{took:?}");
    // A message says so too, but a key takes it away, and the last one can have
    // come after it.
    ede.sees("[Session 1 @ web1 (reconnecting)]");
    // Other tests use the processor too, so a few may take longer, and none waits for
    // as long as the server does. Alone it is 25 ms.
    waits.sort_unstable();
    let most = waits[waits.len() * 95 / 100];
    assert!(most < Duration::from_millis(300), "{most:?}");
    let line = "x".repeat(waits.len().min(60));
    ede.sees(&line);
    desk.remote.server.come_back();
}

/// C8: a page becomes a file of the server when that is back. Its save says
/// what it waits for.
#[test]
fn a_page_is_saved_when_the_server_is_back() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    desk.configure(HTTP);
    let (address, answer) = page();
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.command(Command::OpenUrl);
    ede.sees("[Change]");
    ede.click("[Change]");
    ede.sees("ede target");
    ede.write(&address);
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("1 page");
    answer.join().unwrap();
    ede.command(Command::SaveAs);
    ede.until("not the server", |_| ede.row("Path").starts_with("HOME/"));
    ede.write("~/saved.txt");
    ede.lose(&desk);
    ede.press(KeyCode::Enter);
    ede.sees("Waiting for web1…");
    desk.remote.server.come_back();
    if let Away::Reconnecting { next, .. } = ede.hold().away() {
        ede.connections.pass(next.unwrap());
    }
    ede.has_closed();
    ede.sees("Saved saved.txt to web1");
    let saved = fs::read(desk.remote.path("saved.txt")).unwrap();
    assert_eq!(saved, b"page\n");
}

/// A session can be closed while saves in it wait for the server: the user is
/// asked, and what they discard is not written later.
#[test]
fn a_session_with_a_waiting_save_can_be_closed() {
    let Some(desk) = Desk::new() else { return };
    let notes = desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.lose(&desk);
    ede.write("new ");
    ede.command(Command::Save);
    ede.sees("Save of notes.txt waits for web1");
    ede.tries_later();
    ede.command(Command::Sessions);
    ede.sees("[Close Session]");
    ede.click("[Close Session]");
    ede.sees("1 unsaved file will ask to save first.");
    ede.click("[Confirm]");
    ede.sees("web1 is not connected, so Save waits until it is.");
    ede.click("[Discard]");
    ede.sees("Closed Session 1 @ web1");
    ede.sees("No open tabs");
    // Nobody needs the server any more, so nothing is tried when it is back.
    ede.until("still needed", |_| ede.connections.find(&web1()).is_none());
    desk.remote.server.come_back();
    let logins = desk.remote.server.logins();
    for _ in 0..5 {
        ede.connections.pass(60 * SECOND);
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(desk.remote.server.logins(), logins);
    assert_eq!(fs::read(&notes).unwrap(), b"one\n");
}

/// The same when nobody knows whether the save has arrived. The user decides
/// that it does not matter.
#[test]
fn a_session_with_a_cut_off_save_can_be_closed() {
    let Some(desk) = Desk::new() else { return };
    let notes = desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.connections.pass(Duration::ZERO);
    let files = ede.hold().files().unwrap();
    let cut = files.clone();
    files.at_each_step(move |step| {
        if step == Step::Confirm {
            cut.cut();
        }
        Ok(())
    });
    ede.write("new ");
    ede.command(Command::Save);
    // The reason comes first, and this after it.
    ede.sees("Save of notes.txt was cut off. ede checks it when web1 is back.");
    desk.remote.server.go();
    ede.command(Command::Sessions);
    ede.sees("[Close Session]");
    ede.click("[Close Session]");
    ede.sees("1 unsaved file will ask to save first.");
    ede.click("[Confirm]");
    ede.sees("web1 is not connected, so Save waits until it is.");
    ede.click("[Discard]");
    ede.sees("Discard acknowledges this.");
    // Not with a second quick click.
    ede.command(Command::FocusPrevious);
    ede.command(Command::Activate);
    ede.sees("Closed Session 1 @ web1");
    ede.sees("No open tabs");
    assert_eq!(fs::read(&notes).unwrap(), b"new one\n");
}

/// A new Tab whose first save waits, or was cut off, does not hold up the end of
/// its Session either.
#[test]
fn a_session_with_a_new_tab_that_waits_can_be_closed() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    for (at, text, written) in [
        (Step::Create, "Save of new.txt waits for web1", None),
        (
            Step::Confirm,
            "Save of new.txt was cut off. ede checks it when web1 is back.",
            Some("new"),
        ),
    ] {
        let mut ede = desk.start();
        open(&mut ede, &desk, "notes.txt");
        ede.command(Command::New);
        ede.write("new");
        ede.command(Command::SaveAs);
        ede.until("not the server", |_| ede.row("Path") == "HOME/");
        ede.write("new.txt");
        ede.connections.pass(Duration::ZERO);
        let files = ede.hold().files().unwrap();
        let cut = files.clone();
        files.at_each_step(move |step| {
            if step == at {
                cut.cut();
            }
            Ok(())
        });
        ede.press(KeyCode::Enter);
        ede.sees(text);
        desk.remote.server.go();
        ede.command(Command::Sessions);
        ede.sees("[Close Session]");
        ede.click("[Close Session]");
        ede.sees("[Discard All]");
        ede.click("[Discard All]");
        ede.sees("[Confirm]");
        ede.click("[Confirm]");
        ede.sees("Closed Session 1 @ web1");
        let path = desk.remote.path("new.txt");
        let found = fs::read_to_string(path).ok();
        assert_eq!(found.as_deref(), written);
        drop(ede);
        desk.remote.server.come_back();
    }
}

/// The connection drops while the question about unsaved changes is open, with
/// the focus on Save. Save goes away, and Enter must not give the text up.
#[test]
fn a_drop_during_the_quit_question_discards_nothing() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.write("new ");
    ede.command(Command::Quit);
    ede.sees("[Discard]");
    ede.press(KeyCode::Tab);
    ede.sees(">Save<");
    ede.lose(&desk);
    ede.sees("web1 is not connected, so this file cannot be saved now.");
    ede.sees("[Discard]   >Cancel<");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("1 new one");
}

/// Save in the question of a close leaves the save waiting, and the tab open.
/// Nobody is held up by a question that has no answer.
#[test]
fn save_in_a_question_does_not_wait_for_the_server() {
    let Some(desk) = Desk::new() else { return };
    let notes = desk.remote.write("notes.txt", b"one\n");
    let other = desk.remote.write("other.txt", b"two\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.write("new ");
    ede.lose(&desk);
    let waits = "Save of notes.txt waits for web1";
    ede.command(Command::CloseTab);
    ede.sees("[Discard]");
    ede.click("[Save]");
    ede.has_closed();
    ede.sees(waits);
    ede.write("and more ");
    ede.sees("1 new and more one");
    // The same for a session. Closing it can begin again.
    for _ in 0..2 {
        ede.command(Command::Sessions);
        ede.sees("[Close Session]");
        ede.click("[Close Session]");
        ede.sees("1 unsaved file will ask to save first.");
        ede.click("[Confirm]");
        ede.sees("[Discard]");
        ede.click("[Save]");
        ede.has_closed();
        ede.sees(waits);
    }
    desk.remote.server.come_back();
    ede.connections.pass(ede.hold().next_try());
    ede.sees("Saved notes.txt to web1");
    assert_eq!(fs::read(&notes).unwrap(), b"new and more one\n");
    ede.sees("[Session 1 @ web1] ");

    // To quit, one save stands behind another one that has no answer.
    ede.connections.pass(60 * SECOND);
    ede.write("late ");
    ede.command(Command::OpenUrl);
    ede.sees("other.txt");
    ede.write("other.txt");
    ede.press(KeyCode::Enter);
    ede.sees("1 two");
    ede.write("late ");
    desk.remote.server.freeze();
    ede.command(Command::Save);
    ede.command(Command::Quit);
    ede.sees("notes.txt on web1");
    ede.click("[Save]");
    ede.lose(&desk);
    ede.sees("web1 is not connected, so this file cannot be saved now.");
    // Nothing is discarded before ede has asked again, a moment later. The next
    // question must not get a click that was meant for this one.
    let is_next = |ede: &Program| ede.screen().contains("other.txt on web1");
    let end = deadline();
    while !is_next(&ede) {
        assert!(Instant::now() < end, "{}", ede.screen());
        ede.click("[Discard]");
        let end = Instant::now() + 5 * SECOND;
        while !is_next(&ede) && Instant::now() < end {
            thread::sleep(Duration::from_millis(5));
        }
    }
    ede.sees("web1 is not connected, so this file cannot be saved now.");
    ede.press(KeyCode::Esc);
    ede.has_closed();
    assert_eq!(fs::read(&other).unwrap(), b"two\n");
}

/// The same for a new tab that gets its name in the question, and whose save is
/// cut off. To quit is no loss for it, and the question says so.
#[test]
fn a_new_tab_that_waits_holds_up_nothing() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.command(Command::New);
    ede.write("new");
    ede.connections.pass(Duration::ZERO);
    let files = ede.hold().files().unwrap();
    let cut = files.clone();
    files.at_each_step(move |step| {
        if step == Step::Create {
            cut.cut();
        }
        Ok(())
    });
    ede.command(Command::CloseTab);
    ede.sees("[Discard]");
    ede.click("[Save]");
    ede.until("not the server", |_| ede.row("Path") == "HOME/");
    ede.write("new.txt");
    ede.press(KeyCode::Enter);
    ede.sees("Save of new.txt waits for web1");
    desk.remote.server.go();
    ede.has_closed();
    ede.write("er");
    ede.sees("1 newer");
    ede.command(Command::Quit);
    ede.sees("web1 is not connected. Discard gives up the save and keeps the text.");
    ede.press(KeyCode::Esc);
    ede.has_closed();
    // Typing began a try. That has to fail before the server is there again.
    let next = ede.hold().next_try();
    desk.remote.server.come_back();
    ede.connections.pass(next);
    ede.sees("Saved captured revision; newer edits unsaved");
    assert_eq!(fs::read(desk.remote.path("new.txt")).unwrap(), b"new");
}

/// C10: a path that is looked at when the connection drops waits as well.
#[test]
fn a_path_waits_for_the_server() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    desk.remote.write("other.txt", b"other\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    for (command, name, then) in [
        (Command::SaveAs, "new.txt", "Saved new.txt to web1"),
        (Command::OpenUrl, "other.txt", "1 other"),
    ] {
        ede.command(command);
        ede.sees("other.txt");
        ede.write(name);
        ede.until("no name", |_| ede.row("Path").ends_with(name));
        // The answer about what was typed until now is there.
        thread::sleep(Duration::from_millis(500));
        desk.remote.server.freeze();
        ede.press(KeyCode::Enter);
        ede.lose(&desk);
        ede.sees("Waiting for web1…");
        assert!(!ede.screen().contains("ended"), "{}", ede.screen());
        desk.remote.server.come_back();
        ede.connections.pass(ede.hold().next_try());
        ede.has_closed();
        ede.sees(then);
        ede.connections.pass(60 * SECOND);
    }
}

/// Who leaves Open Remote while it logs in does not want that any more. No
/// question comes later, and a server that the user has left stays so.
#[test]
fn a_login_ends_with_open_remote() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.command(Command::DisconnectServer);
    ede.sees("[Session 1 @ web1 (disconnected)] ");
    fs::write(desk.remote.fixture.home.join("known"), "").unwrap();
    desk.remote.server.freeze();
    ede.command(Command::OpenUrl);
    ede.click("[Change]");
    ede.sees("ede target");
    ede.press(KeyCode::Enter);
    ede.sees("Waiting for web1");
    ede.press(KeyCode::Esc);
    ede.press(KeyCode::Esc);
    ede.has_closed();
    desk.remote.server.come_back();
    thread::sleep(SECOND);
    ede.write("text ");
    ede.sees("1 text one");
    assert!(!ede.has_dialog());
    ede.sees("[Session 1 @ web1 (disconnected)] ");
    // The same when the server could not be reached, and the dialog waits on.
    desk.remote.server.go();
    ede.command(Command::OpenUrl);
    ede.click("[Change]");
    ede.sees("ede target");
    ede.press(KeyCode::Enter);
    ede.tries_later();
    ede.sees("Waiting for web1");
    ede.press(KeyCode::Esc);
    ede.press(KeyCode::Esc);
    ede.has_closed();
    ede.sees("[Session 1 @ web1 (disconnected)] ");
}

/// Reconnect before anything needed the server: the page and the status line
/// tell how that ends.
#[test]
fn a_first_login_by_command_is_told() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"one\n");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.command(Command::New);
    ede.write("new");
    ede.sees("Scratch checkpoint retained");
    drop(ede);
    let mut ede = desk.start();
    ede.sees(">default<");
    ede.command(Command::Sessions);
    ede.sees("Session 1 @ web1");
    ede.press(KeyCode::Down);
    ede.press(KeyCode::Enter);
    ede.sees("Not connected to web1.");
    ede.command(Command::NextTab);
    assert!(!ede.screen().contains("1 new"));
    desk.remote.server.go();
    ede.command(Command::ReconnectServer);
    ede.sees("Could not reach web1");
    desk.remote.server.come_back();
    ede.command(Command::ReconnectServer);
    ede.sees("1 new");
    ede.sees("Reconnected Session 1 @ web1");
}
