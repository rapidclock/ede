//! Follow Remote File: its dialog, and what becomes of the followed file.

use super::*;
use crate::command::Movement;
use std::{io::Write, os::unix::fs::symlink, path::Path};

fn append(path: &Path, text: &[u8]) {
    let mut file = fs::File::options().append(true).open(path).unwrap();
    file.write_all(text).unwrap();
}

/// C11, C14 and C16: the dialog for a file to follow, from a session of this
/// computer, and the tab that it makes.
#[test]
fn a_file_of_a_server_is_followed() {
    let Some(desk) = Desk::new() else { return };
    let lines: String = (1..=60).map(|number| format!("line {number}\n")).collect();
    let log = desk.remote.write("app.log", lines.as_bytes());
    fs::create_dir(desk.remote.path("old")).unwrap();
    desk.remote.write("old/older.log", b"older\n");
    let mut ede = desk.start();
    ede.command(Command::FollowRemoteFile);
    ede.sees("web1");
    ede.until("the hosts were not read", |screen| {
        !screen.contains("Reading")
    });
    assert_eq!(
        ede.dialog(),
        [
            " Follow Remote File ──────────────────────────────────────────────────",
            " Pick an SSH server, or type an ssh:// address below",
            " > web1   ADDRESS                                          ede target",
        ]
        .into_iter()
        .chain([""; 13])
        .chain([
            "──────────────────────────────────────────────────────────────────────",
            " Address",
            "                                                    [Follow] [Cancel]",
            "──────────────────────────────────────────────────────────────────────",
        ])
        .collect::<Vec<_>>()
    );
    // What it says to an address that is not one of a file to follow.
    ede.write("https://example.com/app.log");
    assert!(!ede.screen().contains("Opens read-only."));
    ede.press(KeyCode::Enter);
    let expected = [
        " Follow needs an ssh:// address. For HTTP(S), open the address and",
        " use Poll Remote Tab.",
    ];
    assert_eq!(ede.dialog()[1..3], expected);
    ede.replace("ssh://web1");
    let expected = "No path given: lists your home folder on web1.";
    assert_eq!(ede.first_line(), expected);
    ede.click("[Follow]");
    ede.sees("app.log");
    assert_eq!(ede.head().0, "Follow Remote File");
    assert_eq!(ede.row("Path"), "HOME/");
    assert_eq!(ede.files(), ["> old/", "app.log"]);
    let dialog = ede.dialog();
    assert!(dialog.iter().any(|line| line.starts_with(" Server web1  ")));
    let buttons = &dialog[dialog.len() - 2];
    assert_eq!(
        buttons.split_whitespace().collect::<Vec<_>>(),
        ["[Up]", "[Follow]", "[Cancel]"]
    );

    // Back to the servers, and then the folder that an address names.
    ede.click("[Change]");
    ede.sees("ede target");
    assert_eq!(ede.head().0, "Follow Remote File");
    let old = desk.remote.path("old");
    ede.write(&format!("ssh://web1{}", old.display()));
    ede.press(KeyCode::Enter);
    ede.sees("older.log");
    assert_eq!(ede.row("Path"), "HOME/old/");
    ede.click("[Up]");
    ede.sees("app.log");
    ede.press(KeyCode::Down);
    assert_eq!(ede.selected(), "app.log");
    ede.press(KeyCode::Enter);
    ede.has_closed();

    // It opens at its end, and stays there.
    ede.sees("[Session 1 @ web1]");
    ede.sees("60 line 60");
    ede.sees("Waiting for more");
    append(&log, b"line 61\n");
    ede.sees("61 line 61");
    // The user reads further up: nothing moves, and the new text is told.
    ede.command(Command::ToggleFollow);
    ede.sees("Paused");
    ede.command(Command::Move(Movement::Start, false));
    ede.sees(" 1 line 1 ");
    append(&log, b"line 62\n");
    ede.sees("Paused · new text");
    ede.sees(" 1 line 1 ");
    ede.write("x");
    ede.sees("read-only");
    ede.command(Command::ToggleFollow);
    ede.sees("62 line 62");
}

/// C14: where a followed file opens from a session on a server.
#[test]
fn a_followed_file_stays_with_its_server() {
    let Some(desk) = Desk::new() else { return };
    let server = &desk.remote.server;
    desk.configure(&format!(
        "[[ssh.targets]]\nname = \"web2\"\nhost = \"127.0.0.1\"\nport = {}\n\n\
         [ssh.targets.options]\nIdentityFile = \"{}\"\nIdentitiesOnly = \"yes\"\n\
         IdentityAgent = \"none\"\nUserKnownHostsFile = \"{}\"\n",
        server.port(),
        server.key(),
        desk.remote.fixture.home.join("known").display(),
    ));
    desk.remote.write("notes.txt", b"one\n");
    desk.remote.write("app.log", b"a line\n");
    fs::write(desk.here().join("here.log"), "here\n").unwrap();
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    ede.sees("[Session 1 @ web1]");
    // The files of its server come at once.
    ede.command(Command::FollowRemoteFile);
    ede.sees("app.log");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("1 a line");
    ede.sees("Following");
    ede.sees("notes.txt");
    ede.sees("[Session 1 @ web1]");
    // One on another server.
    ede.command(Command::FollowRemoteFile);
    ede.sees("[Change]");
    ede.click("[Change]");
    ede.sees("web2");
    let path = desk.remote.path("app.log");
    ede.write(&format!("ssh://web2{}", path.display()));
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("[Session 2 @ web2]");
    ede.sees("1 a line");
    // Follow File is about this computer.
    ede.command(Command::FollowFile);
    ede.sees("here.log");
    let expected = "On this computer. The file is followed in a new local Session.";
    assert_eq!(ede.first_line(), expected);
    ede.press(KeyCode::Enter);
    ede.has_closed();
    ede.sees("1 here");
    ede.sees("[Session 3]");
}

/// C13 and C16: what a follower says while its server is away.
#[test]
fn a_follower_waits_for_its_server() {
    let Some(desk) = Desk::new() else { return };
    let log = desk.remote.write("app.log", b"one\n");
    let mut ede = desk.start();
    follow(&mut ede, &log);
    ede.sees("1 one");
    ede.sees("Following | Waiting for more · 4 bytes");
    ede.lose(&desk);
    // The end of the connection is told first, until the next key.
    ede.sees("Connection to web1 lost");
    ede.press(KeyCode::Down);
    ede.sees("Following | waiting for web1 · 4 bytes");
    append(&log, b"two\n");
    desk.remote.server.come_back();
    ede.sees_after_tries("2 two");
    ede.sees("Reconnected to web1");
    ede.press(KeyCode::Down);
    ede.sees("Following | Waiting for more · 8 bytes");
    ede.lose(&desk);
    fs::rename(&log, desk.remote.path("app.log.1")).unwrap();
    desk.remote.write("app.log", b"a new file\n");
    desk.remote.server.come_back();
    ede.sees_after_tries("3 a new file");
    ede.command(Command::TabDetails);
    ede.sees("Latest boundary: File replaced while not connected");
    let dialog = ede.dialog().join("\n");
    assert!(dialog.contains("generation 2"), "{dialog}");
}

/// Follow a file of the server by its address.
#[track_caller]
fn follow(ede: &mut Program, path: &Path) {
    ede.command(Command::FollowRemoteFile);
    ede.sees("Follow Remote File");
    // A session on the server has its files there at once.
    if ede.screen().contains("[Change]") {
        ede.replace(&path.display().to_string());
    } else {
        ede.write(&format!("ssh://web1{}", path.display()));
    }
    ede.press(KeyCode::Enter);
    ede.has_closed();
}

/// What is typed right after the name of a file to follow is not for the text
/// that is still on screen.
#[test]
fn letters_after_the_name_of_a_file_to_follow_change_no_text() {
    let Some(desk) = Desk::new() else { return };
    desk.remote.write("notes.txt", b"");
    let mut ede = desk.start();
    open(&mut ede, &desk, "notes.txt");
    for number in 0..5 {
        let log = desk.remote.write(format!("{number}.log"), b"one\n");
        let tab = format!("{number}.log ×");
        ede.command(Command::FollowRemoteFile);
        ede.sees("[Change]");
        ede.replace(&log.display().to_string());
        let mut keys = vec![KeyCode::Enter];
        while !ede.lines()[0].contains(&tab) {
            // Not one after the other is on screen, as `press` does.
            for code in keys.drain(..) {
                let key = Input::Key(KeyEvent::new(code, KeyModifiers::NONE));
                ede.keys.send(key).unwrap();
                ede.sent += 1;
            }
            // While the dialog looks for the file, they are for its field.
            if !ede.screen().contains("Follow Remote File") {
                keys.push(KeyCode::Char('x'));
            }
            thread::sleep(Duration::from_millis(1));
        }
        ede.sees("1 one");
        ede.command(Command::CloseTab);
        ede.sees("[Discard]");
        ede.click("[Discard]");
        ede.has_closed();
        ede.sees("[Session 1 @ web1]");
        assert!(!ede.lines()[0].contains("*"), "{}", ede.screen());
    }
}

/// What was read can be kept: on the server, as Save As does there, or here.
#[test]
fn the_text_of_a_follower_is_exported_to_its_server() {
    let Some(desk) = Desk::new() else { return };
    let log = desk.remote.write("app.log", b"one\n");
    let mut ede = desk.start();
    follow(&mut ede, &log);
    ede.sees("1 one");
    ede.command(Command::SaveCopy);
    ede.sees("Save Copy to This Computer");
    ede.replace("copy.log");
    ede.press(KeyCode::Enter);
    ede.sees("Saved a copy of app.log to");
    assert_eq!(fs::read(desk.here().join("copy.log")).unwrap(), b"one\n");
    // What is no text ends it.
    append(&log, b"two\n\xff");
    ede.sees("Incomplete capture");
    ede.command(Command::ExportRetained);
    ede.sees("Export Retained Copy (new path)");
    ede.until("no folder", |_| ede.row("Path") == "HOME/");
    assert!(ede.row("Server").starts_with("web1  "));
    // Not over a file, and not over its own.
    for name in ["app.log", "old.log"] {
        desk.remote.write("old.log", b"old\n");
        ede.replace(&desk.remote.path(name).display().to_string());
        ede.press(KeyCode::Enter);
        ede.sees("exists");
    }
    ede.replace(&desk.remote.path("kept.log").display().to_string());
    ede.press(KeyCode::Enter);
    ede.sees("Exported retained copy");
    let kept = fs::read(desk.remote.path("kept.log")).unwrap();
    assert_eq!(kept, b"one\ntwo\n");
    assert_eq!(fs::read(desk.remote.path("old.log")).unwrap(), b"old\n");
    assert_eq!(fs::read_dir(desk.here()).unwrap().count(), 1);
}

/// A program that writes a log can make a new file at any moment, so its name
/// is not free while the file is missing. The same path on this computer is.
#[test]
fn a_copy_of_a_follower_takes_the_name_of_its_file_only_elsewhere() {
    let Some(desk) = Desk::new() else { return };
    fs::create_dir(desk.remote.path("logs")).unwrap();
    let log = desk.remote.write("logs/app.log", b"one\n");
    let link = desk.remote.path("current.log");
    symlink("logs/app.log", &link).unwrap();
    symlink("logs", desk.remote.path("other")).unwrap();
    let mut ede = desk.start();
    follow(&mut ede, &link);
    ede.sees("1 one");
    append(&log, b"\xff");
    ede.sees("Incomplete capture");
    fs::remove_file(&log).unwrap();
    // It leads to the next log, which is not there yet.
    fs::remove_file(&link).unwrap();
    symlink("logs/next.log", &link).unwrap();
    for name in [
        "logs/next.log",
        "current.log",
        "logs/app.log",
        "other/app.log",
    ] {
        ede.command(Command::ExportRetained);
        ede.sees("Export Retained Copy (new path)");
        ede.until("no folder", |_| ede.row("Path") == "HOME/");
        ede.replace(&desk.remote.path(name).display().to_string());
        ede.press(KeyCode::Enter);
        ede.sees("Export did not publish");
        ede.press(KeyCode::Esc);
        ede.has_closed();
        assert!(!log.exists() && !link.exists(), "{name}");
        // From now on nothing is there.
        let _ = fs::remove_file(&link);
    }
    // The server of this test is this computer.
    ede.command(Command::SaveCopy);
    ede.sees("Save Copy to This Computer");
    ede.replace(&link.display().to_string());
    ede.press(KeyCode::Enter);
    ede.sees("Saved a copy of current.log to");
    assert_eq!(fs::read(&link).unwrap(), b"one\n");
}

/// C14: `ede --follow ssh://…`.
#[test]
fn a_launch_follows_a_file_of_a_server() {
    let Some(desk) = Desk::new() else { return };
    let log = desk.remote.write("app.log", b"one\n");
    let folder = desk.remote.path("old");
    fs::create_dir(&folder).unwrap();
    let launch = |path: &Path| {
        let address = format!("ssh://web1{}", path.display());
        let startup = crate::split_startup(&[], Some(Path::new(&address)), true);
        desk.launch(WIDE, |place| {
            *place = startup.ok().unwrap();
            Vec::new()
        })
    };
    let ede = launch(&log);
    ede.sees("1 one");
    ede.sees("[Session 1 @ web1]");
    ede.sees("Following");
    append(&log, b"two\n");
    ede.sees("2 two");
    drop(ede);
    let ede = launch(&folder);
    ede.sees("Open old on web1: a folder cannot be opened with piped input or");
    drop(ede);
    let ede = launch(&desk.remote.path("none.log"));
    ede.sees("Open none.log on web1: No such file");
}

/// C15: followers of servers and of this computer have four places together.
#[test]
fn followers_share_four_places() {
    let Some(desk) = Desk::new() else { return };
    let log = desk.remote.write("app.log", b"one\n");
    fs::write(desk.here().join("here.log"), "here\n").unwrap();
    let mut ede = desk.start();
    for count in 1..=4 {
        follow(&mut ede, &log);
        ede.until("no other tab", |_| {
            ede.lines()[0].matches("app.log ×").count() == count
        });
        ede.sees("1 one");
    }
    ede.command(Command::FollowFile);
    ede.sees("here.log");
    ede.press(KeyCode::Enter);
    ede.sees("limit: four live input sources");
    // The session goes meanwhile, which would end a click that has begun.
    ede.sees(">Dismiss<");
    ede.press(KeyCode::Enter);
    ede.has_closed();
    // No session stays that was made for it.
    ede.sees("[Session 1 @ web1]");
    ede.command(Command::CloseTab);
    ede.sees("[Discard]");
    ede.click("[Discard]");
    ede.has_closed();
    // The place is free when the reader of the closed tab has ended.
    let end = deadline();
    loop {
        ede.command(Command::FollowFile);
        ede.sees("here.log");
        ede.press(KeyCode::Enter);
        ede.until("no answer", |screen| {
            screen.contains("1 here") || screen.contains(">Dismiss<")
        });
        if ede.screen().contains("1 here") {
            break;
        }
        assert!(Instant::now() < end, "{}", ede.screen());
        ede.press(KeyCode::Enter);
        ede.has_closed();
    }
}
